//! Работа в фоне (`window/tray.py`): значок в трее, закрытие окна в трей, автозапуск с Windows,
//! фоновая проверка обновлений во всех сборках. И настройки вида, которые применяются при запуске: язык, масштаб, акцент.

use std::rc::Rc;
use std::time::Duration;

use mmu_core::background::{self, ProfileUpdates};
use mmu_core::modrinth::Client;
use mmu_core::{i18n, installer, tr};
use serde_json::Value;
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, with_app, App};
use crate::tray::{self, Tray, TrayEvent};
use crate::{AppWindow, Theme};

/// Раз в 5 минут смотрим, не пора ли проверить; первая проверка — через 3 минуты после запуска.
const TICK: Duration = Duration::from_secs(5 * 60);
const FIRST_CHECK: Duration = Duration::from_secs(3 * 60);
pub const INTERVALS: [i64; 5] = [1, 3, 6, 12, 24];
pub const SCALES: [i64; 5] = [90, 100, 110, 125, 150];

/// Акценты (theme.ACCENTS): ключ, цвет для тёмной и для светлой темы.
pub const ACCENTS: [(&str, u32, u32); 8] = [
    ("green", 0x1bd96a, 0x0ea65a),
    ("blue", 0x4c8dff, 0x2563eb),
    ("violet", 0x9b7bff, 0x7c3aed),
    ("pink", 0xff5fa2, 0xdb2777),
    ("orange", 0xff8a3d, 0xea580c),
    ("amber", 0xf5c84c, 0xb7791f),
    ("teal", 0x2dd4bf, 0x0d9488),
    ("red", 0xff5c5c, 0xdc2626),
];

#[derive(Default)]
pub struct BackgroundState {
    tray: Option<Tray>,
    /// Запуск с --tray (автозапуск): значок нужен, даже если «оставаться в трее» выключено
    started_in_tray: bool,
    busy: bool,
    results: Vec<ProfileUpdates>,
    /// Сборка из последнего уведомления — её откроет щелчок по нему
    announced: Option<String>,
    timers: Vec<slint::Timer>,
}

fn rgb(value: u32) -> Color {
    Color::from_rgb_u8((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// Тёмный или белый текст на акцентной кнопке — что контрастнее.
fn text_on(color: Color) -> Color {
    let luminance = (0.2126 * color.red() as f32 + 0.7152 * color.green() as f32 + 0.0722 * color.blue() as f32) / 255.0;
    if luminance > 0.55 {
        rgb(0x0b0d11)
    } else {
        rgb(0xffffff)
    }
}

fn parse_hex(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6)?;
    u32::from_str_radix(hex, 16).ok().map(rgb)
}

/// Масштаб интерфейса до создания окна: системный масштаб Windows × выбранный в настройках.
pub fn apply_ui_scale(config: &mmu_core::config::Config) {
    let scale = config.setting_i64("ui_scale", 100);
    if scale == 100 || !SCALES.contains(&scale) || std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
        return;
    }
    let factor = system_scale() * scale as f64 / 100.0;
    std::env::set_var("SLINT_SCALE_FACTOR", format!("{factor:.3}"));
}

#[cfg(windows)]
fn system_scale() -> f64 {
    #[link(name = "user32")]
    extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
        fn GetDpiForSystem() -> u32;
    }
    // Как сделает и winit: без этого Windows сообщает 96 точек на дюйм при любом масштабе
    const PER_MONITOR_AWARE_V2: isize = -4;
    unsafe {
        SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2);
        match GetDpiForSystem() {
            0 => 1.0,
            dpi => dpi as f64 / 96.0,
        }
    }
}

#[cfg(not(windows))]
fn system_scale() -> f64 {
    1.0
}

/// Язык: для Rust-строк и для строк разметки (Slint сам выбрал бы язык системы — выбираем явно).
pub fn apply_language(config: &mmu_core::config::Config) {
    let language = config.settings.get("language").and_then(Value::as_str).unwrap_or(i18n::DEFAULT_LANGUAGE).to_string();
    i18n::set_language(&language);
}

pub fn select_ui_language() {
    let code = i18n::language();
    let _ = slint::select_bundled_translation(if code == i18n::DEFAULT_LANGUAGE { "" } else { code });
}

impl App {
    pub fn background_start(&mut self, in_tray: bool) {
        let tray = Tray::new(|event| {
            with_app(|a| a.tray_event(event));
        });
        let ui = ui_of(self);
        ui.set_tray_available(tray.is_some());
        self.background.tray = tray;
        self.background.started_in_tray = in_tray && self.background.tray.is_some();
        ui.window().on_close_requested(|| {
            if with_app(|a| a.hide_to_tray()) != Some(true) {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });
        let tick = slint::Timer::default();
        tick.start(slint::TimerMode::Repeated, TICK, || {
            with_app(|a| a.background_tick());
        });
        let first = slint::Timer::default();
        first.start(slint::TimerMode::SingleShot, FIRST_CHECK, || {
            with_app(|a| a.background_tick());
        });
        self.background.timers = vec![tick, first];
        self.refresh_tray();
    }

    /// Перед выходом: убрать значок из трея.
    pub fn background_stop(&mut self) {
        self.background.timers.clear();
        self.background.tray = None;
    }

    /// Окно показывать при запуске? Нет — запуск с --tray, и значок в трее есть.
    pub fn starts_hidden(&self) -> bool {
        self.background.started_in_tray
    }

    fn tray_wanted(&self) -> bool {
        self.config.setting_bool("close_to_tray", false) || self.background.started_in_tray
    }

    pub(crate) fn refresh_tray(&self) {
        if let Some(tray) = &self.background.tray {
            let window_shown = ui_of(self).window().is_visible();
            tray.set_visible(self.tray_wanted() || !window_shown);
        }
    }

    fn tray_event(&mut self, event: TrayEvent) {
        match event {
            TrayEvent::Toggle => {
                let ui = ui_of(self);
                if ui.window().is_visible() && !ui.window().is_minimized() && tray::main_window_in_front() {
                    if !self.hide_to_tray() {
                        ui.window().set_minimized(true);
                    }
                } else {
                    self.show_window();
                }
            }
            TrayEvent::Open => self.show_window(),
            TrayEvent::Check => self.background_check(true),
            TrayEvent::Quit => {
                let _ = slint::quit_event_loop();
            }
            TrayEvent::MessageClicked => {
                self.show_window();
                if let Some(name) = self.background.announced.take() {
                    if let Some(index) = self.config.profiles.get_index_of(&name) {
                        self.choose_profile(index);
                    }
                }
            }
        }
    }

    pub(crate) fn show_window(&mut self) {
        let ui = ui_of(self);
        let _ = ui.window().show();
        ui.window().set_minimized(false);
        tray::raise_main_window();
        self.refresh_tray();
    }

    /// Закрытие окна при «оставаться в трее». false — трея нет или он не нужен: программа закрывается.
    fn hide_to_tray(&mut self) -> bool {
        if self.background.tray.is_none() || !self.tray_wanted() {
            return false;
        }
        let _ = ui_of(self).window().hide();
        self.refresh_tray();
        if !self.config.setting_bool("tray_hint_shown", false) {
            self.config.set_setting("tray_hint_shown", true);
            self.save_config();
            if let Some(tray) = &self.background.tray {
                tray.notify("Minecraft Mod Updater", tr!("Программа работает в трее и проверяет обновления модов. Выход — в меню значка."));
            }
        }
        true
    }

    // ------------------------------------------------------------------ Фоновая проверка

    fn background_due(&self) -> bool {
        if !self.config.setting_bool("background_check", true) {
            return false;
        }
        let hours = self.config.setting_i64("background_interval_hours", 6).max(1) as f64;
        let last = self.config.settings.get("background_last_check").and_then(Value::as_f64).unwrap_or(0.0);
        mmu_core::game::now() - last >= hours * 3600.0
    }

    fn background_tick(&mut self) {
        if self.background_due() {
            self.background_check(false);
        }
    }

    pub fn background_check(&mut self, manual: bool) {
        if self.background.busy {
            return;
        }
        if self.busy || self.game_is_running() {
            if manual {
                self.toast(tr!("Дождитесь окончания текущей операции."), 2);
            }
            return; // Не мешаем обновлению и игре — проверим на следующем такте
        }
        self.background.busy = true;
        if let Some(tray) = &self.background.tray {
            tray.set_checking(true);
        }
        let config = self.config.clone();
        self.log(&tr!("Фоновая проверка обновлений: сборок {0}", config.profiles.len()));
        self.refresh_background_text();
        std::thread::spawn(move || {
            let log = |text: String| post(move |app| app.log(&text));
            let results = background::check_all(&config, &Client::default(), &|| false, &log);
            post(move |app| app.background_done(results, manual));
        });
    }

    fn background_done(&mut self, results: Vec<ProfileUpdates>, manual: bool) {
        self.background.busy = false;
        if let Some(tray) = &self.background.tray {
            tray.set_checking(false);
        }
        self.config.set_setting("background_last_check", mmu_core::game::now());
        let with_updates: Vec<&ProfileUpdates> = results.iter().filter(|r| !r.updates.is_empty()).collect();
        let total: usize = with_updates.iter().map(|r| r.updates.len()).sum();
        let status = if total > 0 {
            tr!("Обновлений: {0} — {1}", total, background::summary(&with_updates, 3))
        } else {
            tr!("Все моды актуальны").to_string()
        };
        if let Some(tray) = &self.background.tray {
            tray.set_status(&status);
        }
        let fresh: Vec<ProfileUpdates> =
            background::new_updates(&results, self.config.settings.get("notified_updates")).into_iter().cloned().collect();
        self.config.set_setting("notified_updates", background::notified_value(&results));
        self.save_config();
        if !fresh.is_empty() || (manual && total > 0) {
            let announce: Vec<ProfileUpdates> = if fresh.is_empty() { with_updates.into_iter().cloned().collect() } else { fresh };
            self.announce_updates(&announce);
        } else if manual {
            self.toast(tr!("Все моды во всех сборках актуальны."), 1);
        }
        self.background.results = results;
        self.refresh_background_text();
    }

    fn announce_updates(&mut self, results: &[ProfileUpdates]) {
        let total: usize = results.iter().map(|r| r.updates.len()).sum();
        let title = tr!("Доступны обновления модов: {0}", total);
        let refs: Vec<&ProfileUpdates> = results.iter().collect();
        let text = background::summary(&refs, 3);
        let first = results.first().map(|r| r.name.clone());
        self.background.announced = first.clone();
        let ui = ui_of(self);
        let in_front = ui.window().is_visible() && !ui.window().is_minimized() && tray::main_window_in_front();
        if in_front || self.background.tray.is_none() {
            self.toast_with(&format!("{title} ({text})"), 1, tr!("Показать"), 12, move |app| {
                if let Some(index) = first.and_then(|name| app.config.profiles.get_index_of(&name)) {
                    app.choose_profile(index);
                }
            });
        } else if let Some(tray) = &self.background.tray {
            tray.notify(&title, &format!("{text}\n{}", tr!("Нажмите, чтобы открыть.")));
        }
    }

    fn refresh_background_text(&self) {
        let ui = ui_of(self);
        ui.set_background_busy(self.background.busy);
        let text = if self.background.busy {
            tr!("Проверяем обновления…").to_string()
        } else {
            match self.config.settings.get("background_last_check").and_then(Value::as_f64).filter(|t| *t > 0.0) {
                None => tr!("Фоновая проверка ещё не запускалась.").to_string(),
                Some(last) => {
                    let when = chrono::DateTime::from_timestamp(last as i64, 0)
                        .map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
                        .unwrap_or_default();
                    let updates: usize = self.background.results.iter().map(|r| r.updates.len()).sum();
                    if updates > 0 {
                        tr!("Последняя проверка в {0}: обновлений {1}.", when, updates)
                    } else {
                        tr!("Последняя проверка в {0}: все моды актуальны.", when)
                    }
                }
            }
        };
        ui.set_background_text(text.into());
    }

    // ------------------------------------------------------------------ Настройки

    pub(crate) fn load_background_settings(&self) {
        let ui = ui_of(self);
        let languages: Vec<SharedString> = i18n::languages().iter().map(|(_, name)| SharedString::from(*name)).collect();
        let current = self.config.settings.get("language").and_then(Value::as_str).unwrap_or(i18n::language());
        ui.set_language_index(i18n::languages().iter().position(|(code, _)| *code == current).unwrap_or(0) as i32);
        ui.set_languages(ModelRc::new(VecModel::from(languages)));
        let scale = self.config.setting_i64("ui_scale", 100);
        ui.set_scale_index(SCALES.iter().position(|s| *s == scale).unwrap_or(1) as i32);
        let colors: Vec<Color> = ACCENTS.iter().map(|(_, dark, light)| rgb(if ui.get_dark() { *dark } else { *light })).collect();
        ui.set_accent_colors(ModelRc::from(Rc::new(VecModel::from(colors))));
        let accent = self.config.settings.get("accent").and_then(Value::as_str).unwrap_or("green");
        ui.set_accent_index(ACCENTS.iter().position(|(k, _, _)| *k == accent).map_or(-1, |i| i as i32));
        ui.set_close_to_tray(self.config.setting_bool("close_to_tray", false));
        ui.set_autostart(installer::state(&installer::default_paths()).autostart);
        ui.set_background_check(self.config.setting_bool("background_check", true));
        let hours = self.config.setting_i64("background_interval_hours", 6);
        ui.set_background_interval_index(INTERVALS.iter().position(|h| *h == hours).unwrap_or(2) as i32);
        self.refresh_background_text();
    }

    /// Акцент из настроек: ключ из ACCENTS или свой цвет #rrggbb (его задают в Python-версии).
    pub fn apply_accent(&self) {
        let ui = ui_of(self);
        let theme = ui.global::<Theme>();
        let accent = self.config.settings.get("accent").and_then(Value::as_str).unwrap_or("green");
        let colors = match ACCENTS.iter().find(|(k, _, _)| *k == accent) {
            Some((key, _, _)) if *key == "green" => None,
            Some((_, dark, light)) => Some((rgb(*dark), rgb(*light))),
            None => parse_hex(accent).map(|c| (c, c)),
        };
        theme.set_custom_accent(colors.is_some());
        if let Some((dark, light)) = colors {
            theme.set_accent_dark(dark);
            theme.set_accent_light(light);
            theme.set_accent_text_dark(text_on(dark));
            theme.set_accent_text_light(text_on(light));
        }
        // Кружки на странице настроек — под текущую тему
        let model = ui.get_accent_colors();
        if model.row_count() == ACCENTS.len() {
            let colors: Vec<Color> = ACCENTS.iter().map(|(_, dark, light)| rgb(if ui.get_dark() { *dark } else { *light })).collect();
            ui.set_accent_colors(ModelRc::from(Rc::new(VecModel::from(colors))));
        }
    }

    pub fn accent_chosen(&mut self, index: usize) {
        let Some((key, _, _)) = ACCENTS.get(index) else { return };
        self.config.set_setting("accent", *key);
        self.save_config();
        self.apply_accent();
    }

    pub fn language_chosen(&mut self, index: usize) {
        let Some((code, _)) = i18n::languages().get(index).copied() else { return };
        if self.config.settings.get("language").and_then(Value::as_str) == Some(code) {
            return;
        }
        self.config.set_setting("language", code);
        self.save_config();
        self.offer_restart();
    }

    pub fn scale_chosen(&mut self, index: usize) {
        let Some(scale) = SCALES.get(index) else { return };
        self.config.set_setting("ui_scale", *scale);
        self.save_config();
        self.offer_restart();
    }

    fn offer_restart(&mut self) {
        self.toast_with(tr!("Изменения применятся после перезапуска программы"), 0, tr!("Перезапустить"), 15, |app| app.restart());
    }

    /// Запустить программу заново (новая копия дождётся, пока закроется эта).
    pub fn restart(&mut self) {
        if self.busy {
            self.toast(tr!("Дождитесь окончания текущей операции."), 2);
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        match std::process::Command::new(exe).arg(crate::instance::RESTART_FLAG).spawn() {
            Ok(_) => {
                let _ = slint::quit_event_loop();
            }
            Err(e) => self.toast(&tr!("Не удалось перезапустить: {0}", e), 3),
        }
    }

    pub fn autostart_toggled(&mut self, enabled: bool) {
        let paths = installer::default_paths();
        let state = installer::state(&paths);
        // Установленная копия запускается из своей папки, иначе — этот файл
        let exe = if state.installed { state.exe } else { std::env::current_exe().unwrap_or_default() };
        if let Err(e) = installer::set_autostart(&paths, enabled, &exe) {
            self.toast(&tr!("Не удалось изменить автозапуск: {0}", e), 3);
        }
        ui_of(self).set_autostart(installer::state(&paths).autostart);
    }

    pub fn background_interval_chosen(&mut self, index: usize) {
        if let Some(hours) = INTERVALS.get(index) {
            self.config.set_setting("background_interval_hours", *hours);
            self.save_config();
        }
    }
}

pub fn connect(ui: &AppWindow) {
    ui.on_language_chosen(|i| { with_app(|a| a.language_chosen(i.max(0) as usize)); });
    ui.on_scale_chosen(|i| { with_app(|a| a.scale_chosen(i.max(0) as usize)); });
    ui.on_accent_chosen(|i| { with_app(|a| a.accent_chosen(i.max(0) as usize)); });
    ui.on_autostart_toggled(|v| { with_app(|a| a.autostart_toggled(v)); });
    ui.on_background_interval_chosen(|i| { with_app(|a| a.background_interval_chosen(i.max(0) as usize)); });
    ui.on_background_check_now(|| { with_app(|a| a.background_check(true)); });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_text_contrast() {
        assert_eq!(text_on(rgb(0xf5c84c)), rgb(0x0b0d11)); // Янтарь — тёмный текст
        assert_eq!(text_on(rgb(0x2563eb)), rgb(0xffffff));
        assert_eq!(parse_hex("#ff0000"), Some(rgb(0xff0000)));
        assert_eq!(parse_hex("red"), None);
    }
}
