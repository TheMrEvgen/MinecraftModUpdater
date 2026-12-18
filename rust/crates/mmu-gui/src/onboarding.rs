//! Мастер первого запуска: язык и тема → найденные сборки → установка программы.

use std::path::PathBuf;

use mmu_core::launchers::Instance;
use mmu_core::{i18n, installer, tr};
use serde_json::Value;
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{ui_of, with_app, App};
use crate::AppWindow;

const STEPS: i32 = 3;

#[derive(Default)]
pub struct OnboardingState {
    /// Сборки из лаунчеров, которых ещё нет в списке
    found: Vec<Instance>,
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    norm(a) == norm(b)
}

impl App {
    /// Показать мастер, если программа запущена впервые и мастер ещё не проходили.
    pub(crate) fn maybe_onboarding(&mut self) {
        if !mmu_core::config::first_run() || self.config.setting_bool("onboarding_done", false) {
            return;
        }
        self.onboarding_open();
    }

    pub fn onboarding_open(&mut self) {
        // Отмечаем сразу: если программа закроется посреди мастера, второй раз он не появится
        self.config.set_setting("onboarding_done", true);
        self.config.set_setting("install_offered", true);
        self.save_config();

        let known: Vec<PathBuf> = self.config.profiles.values().filter(|p| !p.mods_path.is_empty()).map(|p| p.game_dir()).collect();
        let found: Vec<Instance> = mmu_core::launchers::discover_instances()
            .into_iter()
            .filter(|i| !known.iter().any(|k| same_dir(k, &i.game_dir)))
            .collect();

        let ui = ui_of(self);
        let languages: Vec<SharedString> = i18n::languages().iter().map(|(_, name)| SharedString::from(*name)).collect();
        let current = self.config.settings.get("language").and_then(Value::as_str).unwrap_or(i18n::language());
        let language_index = i18n::languages().iter().position(|(code, _)| *code == current).unwrap_or(0);
        let theme_index = ["system", "dark", "light"].iter().position(|t| *t == self.config.theme).unwrap_or(0);
        let names: Vec<SharedString> = found
            .iter()
            .map(|i| {
                let version = i.game_version.as_deref().unwrap_or("?");
                SharedString::from(format!("{}   ·   {} · {}", i.name, version, mmu_core::launchers::source_title(&i.source)))
            })
            .collect();

        let state = installer::state(&installer::default_paths());
        let install_state = if state.installed || state.running_installed {
            1
        } else if cfg!(windows) && !cfg!(debug_assertions) {
            0
        } else {
            2
        };

        ui.set_ob_step(0);
        ui.set_ob_languages(ModelRc::new(VecModel::from(languages)));
        ui.set_ob_language_index(language_index as i32);
        ui.set_ob_theme_index(theme_index as i32);
        ui.set_ob_found(ModelRc::new(VecModel::from(names)));
        ui.set_ob_add_found(!found.is_empty());
        ui.set_ob_add_manually(found.is_empty() && self.config.profiles.values().all(|p| p.mods_path.is_empty()));
        ui.set_ob_install_state(install_state);
        ui.set_ob_install(true);
        ui.set_ob_desktop(true);
        ui.set_ob_mrpack(true);
        ui.set_ob_protocol(true);
        ui.set_onboarding(true);
        self.onboarding.found = found;
    }

    pub fn onboarding_go(&mut self, delta: i32) {
        let ui = ui_of(self);
        let step = ui.get_ob_step() + delta;
        if step < 0 {
            return;
        }
        if step >= STEPS {
            self.onboarding_finish();
            return;
        }
        ui.set_ob_step(step);
    }

    pub fn onboarding_skip(&mut self) {
        self.onboarding.found.clear();
        ui_of(self).set_onboarding(false);
    }

    fn onboarding_finish(&mut self) {
        let ui = ui_of(self);
        ui.set_onboarding(false);

        // Язык: применится после перезапуска
        let mut restart = false;
        if let Some((code, _)) = i18n::languages().get(ui.get_ob_language_index().max(0) as usize).copied() {
            let current = self.config.settings.get("language").and_then(Value::as_str).unwrap_or(i18n::language());
            if current != code {
                self.config.set_setting("language", code);
                restart = true;
            }
        }

        // Сборки
        let found = std::mem::take(&mut self.onboarding.found);
        let mut added = Vec::new();
        if ui.get_ob_add_found() && !found.is_empty() {
            let channel = self.config.profile().channel.clone();
            self.drop_placeholder();
            for instance in &found {
                let name = self.config.unique_name(&instance.name);
                self.config.profiles.insert(name.clone(), instance.to_profile(&channel));
                added.push(name);
            }
            if let Some(first) = added.first() {
                self.config.current_profile = first.clone();
            }
        }
        self.save_config();
        if !added.is_empty() {
            self.log(&tr!("Мастер первого запуска: добавлено сборок — {0}", added.len()));
            self.refresh_profiles();
            self.forget_results();
            ui.set_page(0);
            self.open_profile();
        }

        // Установка
        let mut installed = None;
        if ui.get_ob_install_state() == 0 && ui.get_ob_install() {
            let paths = installer::default_paths();
            match std::env::current_exe().map_err(anyhow::Error::from).and_then(|exe| {
                installer::install(&paths, &exe, ui.get_ob_desktop(), ui.get_ob_mrpack(), ui.get_ob_protocol())
            }) {
                Ok(steps) => {
                    self.log(&tr!("Установка: {0}", steps.join("; ")));
                    installed = Some(paths.exe());
                }
                Err(e) => self.toast(&tr!("Не удалось установить программу: {0}", e), 3),
            }
        }

        if ui.get_ob_add_manually() {
            self.open_profile_dialog(None);
        }

        if let Some(exe) = installed {
            self.confirm(
                tr!("Программа установлена"),
                tr!("Ярлык в меню «Пуск» готов. Запустить установленную копию? Это окно закроется."),
                tr!("Запустить"),
                false,
                move |_| {
                    crate::instance::stop();
                    if std::process::Command::new(&exe).spawn().is_ok() {
                        let _ = slint::quit_event_loop();
                    }
                },
            );
        } else if restart {
            self.toast_with(tr!("Язык сменится после перезапуска программы"), 0, tr!("Перезапустить"), 15, |app| app.restart());
        }
    }
}

pub fn connect(ui: &AppWindow) {
    ui.on_ob_theme_chosen(|i| { with_app(|a| a.set_theme(i.max(0) as usize)); });
    ui.on_ob_go(|d| { with_app(|a| a.onboarding_go(d)); });
    ui.on_ob_skip(|| { with_app(|a| a.onboarding_skip()); });
}
