//! Обновление программы: проверка выпусков `rust-v*`, загрузка с проверкой SHA-256, замена .exe и перезапуск
//! (как `window/app.py` + `self_update.py` Python-версии).

use mmu_core::tr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mmu_core::modrinth::Client;
use mmu_core::self_update::{self, Release};

use crate::app::{post, ui_of, App};
use crate::instance;

#[derive(Default)]
pub struct UpdateState {
    release: Option<Release>,
    busy: bool,
    status: String,
    cancel: Arc<AtomicBool>,
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn notes_excerpt(notes: &str) -> String {
    let text = notes.trim();
    let cut: String = text.chars().take(700).collect();
    if cut.len() < text.len() {
        format!("{}…", cut.trim_end())
    } else {
        cut
    }
}

impl App {
    /// При запуске: убрать *.old после обновления или перехода и, если пора, проверить новую версию.
    pub fn app_update_startup(&mut self) {
        if let Ok(exe) = std::env::current_exe() {
            let removed = self_update::cleanup_old(&exe);
            if removed > 0 {
                self.log(&tr!("Удалены старые файлы программы после обновления: {0}", removed));
            }
        }
        let last = self.config.settings.get("app_update_last_check").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if self.config.setting_bool("app_update_check", true) && self_update::needs_check(last, now()) {
            self.app_update_check(false);
        }
        self.refresh_app_update();
    }

    pub fn refresh_app_update(&self) {
        let ui = ui_of(self);
        let state = &self.app_update;
        let text = if !state.status.is_empty() {
            state.status.clone()
        } else if let Some(release) = &state.release {
            tr!("Доступна версия {0} (у вас {1}).", release.version, mmu_core::VERSION)
        } else if let Some(last) = self.config.settings.get("app_update_last_check").and_then(|v| v.as_f64()).filter(|l| *l > 0.0) {
            let when = chrono::DateTime::from_timestamp(last as i64, 0)
                .map(|d| d.with_timezone(&chrono::Local).format("%d.%m.%Y %H:%M").to_string())
                .unwrap_or_default();
            tr!("Версия {0} — последняя (проверено {1}).", mmu_core::VERSION, when)
        } else {
            tr!("Версия {0}.", mmu_core::VERSION)
        };
        ui.set_app_update_text(text.into());
        ui.set_app_update_available(state.release.is_some());
        ui.set_app_update_busy(state.busy);
        ui.set_app_update_check(self.config.setting_bool("app_update_check", true));
    }

    /// Кнопки в «Настройках»: «Проверить» (false) и «Обновить» (true).
    pub fn app_update_run(&mut self, install: bool) {
        match self.app_update.release.clone() {
            Some(release) if install => self.app_update_install(release),
            _ => self.app_update_check(true),
        }
    }

    fn app_update_check(&mut self, manual: bool) {
        if self.app_update.busy {
            return;
        }
        self.app_update.busy = true;
        self.app_update.status = tr!("Проверяю…").into();
        self.refresh_app_update();
        std::thread::spawn(move || {
            let result = self_update::check(Client::default().agent(), mmu_core::VERSION);
            post(move |app| app.app_update_checked(result, manual));
        });
    }

    fn app_update_checked(&mut self, result: anyhow::Result<Option<Release>>, manual: bool) {
        self.app_update.busy = false;
        self.app_update.status.clear();
        match result {
            Ok(release) => {
                self.config.set_setting("app_update_last_check", now());
                self.config.set_setting("app_update_latest", release.as_ref().map(|r| r.version.clone()).unwrap_or_default());
                self.save_config();
                self.app_update.release = release.clone();
                match release {
                    Some(release) if manual => self.app_update_offer(release),
                    Some(release) => {
                        let text = tr!("Доступна новая версия программы: {0}", release.version);
                        self.toast_with(&text, 1, tr!("Подробнее"), 15, move |app| app.app_update_offer(release));
                    }
                    None if manual => self.toast(tr!("Установлена последняя версия программы"), 1),
                    None => {}
                }
            }
            Err(e) if manual => self.toast(&tr!("Не удалось проверить обновления: {0}", format!("{:#}", e)), 3),
            Err(e) => self.log(&tr!("Проверка обновлений программы: {0}", format!("{:#}", e))),
        }
        self.refresh_app_update();
    }

    fn app_update_offer(&mut self, release: Release) {
        let mut text = notes_excerpt(&release.notes);
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(tr!("Программа скачает новую версию, проверит контрольную сумму и перезапустится. Сборки и настройки останутся."));
        let title = tr!("Версия {0} (у вас {1})", release.version, mmu_core::VERSION);
        self.confirm_or(&title, &text, tr!("Обновить"), move |app| app.app_update_install(release), |_| {});
    }

    fn app_update_install(&mut self, release: Release) {
        if cfg!(debug_assertions) {
            self.toast(tr!("Отладочная сборка не обновляется сама — соберите программу заново"), 2);
            return;
        }
        if self.busy {
            self.toast(tr!("Дождитесь окончания проверки или обновления модов"), 2);
            return;
        }
        let Ok(current) = std::env::current_exe() else {
            self.toast(tr!("Не удалось определить файл программы"), 3);
            return;
        };
        self.app_update.busy = true;
        self.app_update.status = tr!("Скачиваю версию {0}…", release.version);
        self.refresh_app_update();
        self.toast(&tr!("Скачиваю версию {0}…", release.version), 0);
        let cancel = self.app_update.cancel.clone();
        std::thread::spawn(move || {
            let last = std::sync::Mutex::new(0u64);
            let progress = |done: u64, total: u64| {
                let percent = (done * 100).checked_div(total).unwrap_or(0);
                let mut last = last.lock().unwrap();
                if percent >= *last + 5 {
                    *last = percent;
                    post(move |app| {
                        app.app_update.status = tr!("Скачиваю… {0}%", percent);
                        app.refresh_app_update();
                    });
                }
            };
            let result = self_update::download(Client::default().agent(), &release, &self_update::downloads_folder(), &progress, &cancel)
                .and_then(|path| self_update::replace_executable(&path, &current).map(|_| current.clone()));
            post(move |app| app.app_update_installed(result));
        });
    }

    fn app_update_installed(&mut self, result: anyhow::Result<std::path::PathBuf>) {
        self.app_update.busy = false;
        self.app_update.status.clear();
        match result {
            Ok(exe) => {
                self.log(tr!("Программа обновлена — перезапуск"));
                instance::stop();
                let mut command = std::process::Command::new(&exe);
                command.arg(instance::RESTART_FLAG);
                match command.spawn() {
                    Ok(_) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(e) => self.toast(&tr!("Новая версия установлена, но не запустилась ({0}) — откройте программу заново", e), 3),
                }
            }
            Err(e) => self.toast(&tr!("Не удалось обновить программу: {0}", format!("{:#}", e)), 3),
        }
        self.refresh_app_update();
    }
}
