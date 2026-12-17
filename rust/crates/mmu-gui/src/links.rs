//! Аргументы от второй копии программы и ссылки `modupdater://` (как `handle_external` Python-версии),
//! удаление программы из «Установки программ» (`--uninstall`).

use std::path::PathBuf;

use mmu_core::installer;
use mmu_core::modrinth::Client;
use slint::ComponentHandle;

use crate::app::{post, ui_of, with_app, App};
use crate::instance;

/// Из потока второй копии — в окно.
pub fn post_external(args: Vec<String>) {
    post(move |app| app.handle_external(args));
}

pub fn open_link(link: &str) {
    with_app(|a| a.open_link(link));
}

pub fn uninstall_flow() {
    with_app(|a| a.uninstall_flow());
}

impl App {
    /// Файл сборки, папка или ссылка, переданные при запуске или второй копией программы.
    pub fn handle_external(&mut self, args: Vec<String>) {
        if args == ["--tray"] {
            return; // Повторный автозапуск — программа и так работает
        }
        let ui = ui_of(self);
        let _ = ui.window().show();
        ui.window().set_minimized(false);
        for arg in args {
            if arg == "--activate" {
                continue;
            }
            if arg.to_lowercase().starts_with("modupdater:") {
                self.open_link(&arg);
                continue;
            }
            let path = PathBuf::from(&arg);
            let lower = arg.to_lowercase();
            if (lower.ends_with(".mrpack") || lower.ends_with(".zip")) && path.is_file() {
                self.open_modpack_file(&path);
            } else if path.is_dir() {
                crate::app::open_path(&path);
            }
        }
    }

    /// `modupdater://import/<строка>`, `mod/<slug>`, `profile/<имя>`, `mrpack?url=https://…`.
    pub fn open_link(&mut self, link: &str) {
        let Some((action, value, params)) = instance::parse_link(link) else {
            self.toast(&format!("Неизвестная ссылка: {link}"), 2);
            return;
        };
        match action.as_str() {
            "import" if !value.is_empty() => {
                ui_of(self).set_page(0);
                self.import_open_with(&value);
            }
            "mod" if !value.is_empty() => self.catalog_search_like(0, value, None),
            "profile" if self.config.profiles.contains_key(&value) => {
                let index = self.config.profiles.get_index_of(&value).unwrap_or(0);
                ui_of(self).set_page(0);
                self.choose_profile(index);
            }
            "mrpack" => match params.iter().find(|(k, _)| k == "url").map(|(_, v)| v.clone()) {
                Some(url) if url.to_lowercase().starts_with("https://") => self.open_remote_mrpack(url),
                Some(_) => self.toast("Сборку можно открыть только по адресу https://", 2),
                None => self.toast(&format!("Неизвестная ссылка: {link}"), 2),
            },
            "profile" => self.toast(&format!("Сборки «{value}» нет в программе"), 2),
            _ => self.toast(&format!("Неизвестная ссылка: {link}"), 2),
        }
    }

    fn open_remote_mrpack(&mut self, url: String) {
        self.toast("Скачиваю сборку…", 0);
        std::thread::spawn(move || {
            let target = std::env::temp_dir().join("modupdater-import.mrpack");
            let result = mmu_core::loaders::download(Client::default().agent(), &url, &target);
            post(move |app| match result {
                Ok(()) => app.open_modpack_file(&target),
                Err(e) => app.toast(&format!("Не удалось скачать сборку: {e:#}"), 3),
            });
        });
    }

    /// «Удалить» в «Установке программ»: подтверждение, затем вопрос о настройках; после удаления окно закрывается.
    pub fn uninstall_flow(&mut self) {
        let text = "Будут удалены программа, ярлыки и связь с файлами .mrpack и ссылками modupdater://. \
                    Ваши сборки, моды и бэкапы в папках игры не затрагиваются.";
        self.confirm_or(
            "Удаление Minecraft Mod Updater",
            text,
            "Удалить",
            |app| {
                app.confirm_or(
                    "Настройки программы",
                    "Удалить также настройки, заметки и кэш программы? Если оставить — они подхватятся при новой установке.",
                    "Удалить настройки",
                    |app| app.uninstall_now(true),
                    |app| app.uninstall_now(false),
                );
            },
            |_| {
                let _ = slint::quit_event_loop();
            },
        );
    }

    fn uninstall_now(&mut self, remove_data: bool) {
        let paths = installer::default_paths();
        let running_installed = installer::state(&paths).running_installed;
        instance::stop();
        let done = installer::uninstall(&paths, remove_data, running_installed);
        self.log(&format!("Удаление: {}", done.join("; ")));
        self.confirm_or(
            "Программа удалена",
            "Ярлыки и записи удалены. Окно закроется — папка программы будет удалена следом.",
            "Закрыть",
            |_| {
                let _ = slint::quit_event_loop();
            },
            |_| {
                let _ = slint::quit_event_loop();
            },
        );
    }
}
