//! Перенос сборки в другой лаунчер, удаление с диска, сервер и обмен сборками (как `window/transfer.py`,
//! `window/profiles.py` и `_build_modpack_server` в Python-версии).

use mmu_core::tr;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use mmu_core::catalog::{self, Source, Sources};
use mmu_core::config::{self, Profile};
use mmu_core::modrinth::{Client, Version};
use mmu_core::view::format_size;
use mmu_core::{curseforge, exporters, github, java, loaders, modpack, modpack_maint as maint, ops, server, transfer, Content, ModEntry};
use serde_json::Value;
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, App};

/// Что показывает окно со строкой сборки.
enum TextMode {
    Share(Value),
    ServerJson(Value),
    Import,
    /// Ручная связь мода с репозиторием GitHub: ключ связи
    GithubLink(String),
    /// Отчёт только для чтения (сравнение сборок)
    Report,
    /// Название нового набора модов
    PresetName,
}

#[derive(Default)]
pub struct ToolsState {
    /// Перенос: (сборка, лаунчеры на выбор)
    transfer: Option<(String, Vec<(String, PathBuf)>)>,
    text: Option<TextMode>,
}

fn loader_version_or_latest(agent: &ureq::Agent, profile: &Profile) -> String {
    if !profile.loader_version.is_empty() {
        return profile.loader_version.clone();
    }
    loaders::latest_loader_version(agent, &profile.loader, &profile.game_version).ok().flatten().unwrap_or_default()
}

fn save_dialog(title: &str, file_name: &str, filter: (&str, &[&str])) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).set_file_name(file_name).add_filter(filter.0, filter.1).save_file()
}

/// Идёт ли игра этой сборки: Windows не даёт переименовать jar, открытый Java.
pub(crate) fn game_running(game_dir: &Path) -> bool {
    std::fs::read_dir(game_dir.join("mods"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jar")))
                .any(|p| mmu_core::install::is_locked(&p))
        })
        .unwrap_or(false)
}

fn names_list(names: &[String], limit: usize) -> String {
    let mut text = names.iter().take(limit).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > limit {
        text.push_str(&format!(" (+{})", names.len() - limit));
    }
    text
}

impl App {
    /// Моды текущей сборки (последняя проверка или прочитанное с диска).
    pub(crate) fn mod_entries(&self) -> Vec<ModEntry> {
        let key = (self.config.current_profile.clone(), Content::Mods);
        match self.results.get(&key) {
            Some(entries) => entries.clone(),
            None if self.content == Content::Mods => self.entries.clone(),
            None => Vec::new(),
        }
    }

    // ------------------------------------------------------------------ Перенос в другой лаунчер

    pub fn transfer_open(&mut self, name: &str) {
        let Some(profile) = self.config.profiles.get(name).cloned() else { return };
        if profile.mods_path.is_empty() || !profile.game_dir().is_dir() {
            self.toast(tr!("Папки сборки нет на диске — переносить нечего."), 2);
            return;
        }
        let kinds: Vec<(String, PathBuf)> =
            transfer::available_launchers().into_iter().filter(|(k, _)| *k != profile.source).collect();
        let options: Vec<SharedString> = kinds
            .iter()
            .map(|(k, _)| match k.as_str() {
                "curseforge" => tr!("CurseForge App — архив для импорта (старая сборка останется)").into(),
                other => transfer::launcher_title(other).into(),
            })
            .collect();
        let ui = ui_of(self);
        ui.set_tr_source(name.into());
        ui.set_tr_name(name.into());
        ui.set_tr_options(ModelRc::new(VecModel::from(options)));
        ui.set_tr_index(0);
        ui.set_tr_keep(false);
        ui.set_tr_error(SharedString::new());
        ui.set_tr_busy(false);
        ui.set_tr_visible(true);
        self.tools.transfer = Some((name.into(), kinds));
    }

    pub fn transfer_cancel(&mut self) {
        if !ui_of(self).get_tr_busy() {
            self.tools.transfer = None;
            ui_of(self).set_tr_visible(false);
        }
    }

    pub fn transfer_ok(&mut self) {
        let ui = ui_of(self);
        let Some((name, kinds)) = self.tools.transfer.clone() else { return };
        let Some((kind, root)) = kinds.get(ui.get_tr_index() as usize).cloned() else { return };
        let Some(profile) = self.config.profiles.get(&name).cloned() else { return };
        if self.busy {
            ui.set_tr_error(tr!("Дождитесь окончания текущей операции.").into());
            return;
        }
        if kind == "modrinth" && mmu_core::modrinth_app::running() {
            ui.set_tr_error(tr!("Закройте Modrinth App — пока оно открыто, сборку в него не добавить.").into());
            return;
        }
        if game_running(&profile.game_dir()) {
            ui.set_tr_error(tr!("Закройте игру этой сборки — её файлы сейчас заняты.").into());
            return;
        }
        let new_name = ui.get_tr_name().trim().to_string();
        let new_name = if new_name.is_empty() { name.clone() } else { new_name };
        let keep = ui.get_tr_keep();
        ui.set_tr_busy(true);
        ui.set_tr_error(SharedString::new());
        self.log(&tr!("Перенос сборки «{0}» в {1}", name, transfer::launcher_title(&kind)));
        std::thread::spawn(move || {
            let client = Client::default();
            let progress = |text: &str| {
                let text = text.to_string();
                post(move |app| ui_of(app).set_tr_error(text.into()));
            };
            let loader = (!profile.loader.is_empty()).then_some(profile.loader.as_str());
            let result = transfer::transfer(
                client.agent(),
                &profile.game_dir(),
                &kind,
                &root,
                &new_name,
                &profile.game_version,
                loader,
                Some(profile.loader_version.as_str()),
                keep,
                &progress,
            );
            post(move |app| app.transfer_done(name, new_name, kind, keep, result));
        });
    }

    fn transfer_done(&mut self, name: String, new_name: String, kind: String, keep: bool, result: anyhow::Result<modpack::Target>) {
        let ui = ui_of(self);
        ui.set_tr_busy(false);
        let title = transfer::launcher_title(&kind);
        let target = match result {
            Ok(target) => target,
            Err(e) => {
                ui.set_tr_error(tr!("Не удалось перенести сборку в {0}: {1}", title, format!("{:#}", e)).into());
                return;
            }
        };
        ui.set_tr_visible(false);
        self.tools.transfer = None;
        if let Some(zip) = target.curseforge_zip.clone() {
            self.toast_with(
                &tr!("Архив для CurseForge App готов: {0}. В приложении: «Создать профиль» → «Импорт».", zip.display()),
                1,
                tr!("Показать"),
                30,
                move |_| ops::show_in_explorer(&zip),
            );
            return;
        }
        let Some(old) = self.config.profiles.get(&name).cloned() else { return };
        let mut updated = old.clone();
        updated.mods_path = target.game_dir.display().to_string();
        updated.source = target.source.clone();
        updated.extra.shift_remove("launcher_id");
        if !target.launcher_id.is_empty() {
            updated.extra.insert("launcher_id".into(), target.launcher_id.clone().into());
        }
        let key = if keep {
            let key = self.config.unique_name(&new_name);
            self.config.profiles.insert(key.clone(), updated);
            key
        } else {
            let key = if new_name != name && self.config.profiles.contains_key(&new_name) { name.clone() } else { new_name };
            let index = self.config.profiles.get_index_of(&name).unwrap_or(0);
            self.config.profiles.shift_remove(&name);
            self.config.profiles.shift_insert(index, key.clone(), updated);
            self.results.retain(|(p, _), _| *p != name);
            self.checked_at.retain(|(p, _)| *p != name);
            key
        };
        self.config.current_profile = key.clone();
        self.save_config();
        self.open_profile();
        let dir = target.game_dir.clone();
        self.toast_with(&tr!("Сборка «{0}» теперь в {1}.", key, title), 1, tr!("Открыть папку"), 12, move |_| ops::open(&dir.display().to_string()));
    }

    // ------------------------------------------------------------------ Удаление с диска

    pub fn delete_files(&mut self, name: &str) {
        let Some(profile) = self.config.profiles.get(name).cloned() else { return };
        if self.busy {
            self.toast(tr!("Дождитесь окончания текущей операции."), 2);
            return;
        }
        let deletion = match transfer::deletion_plan(&profile) {
            Ok(deletion) => deletion,
            Err(e) => {
                self.toast(&format!("{e:#}"), 2);
                return;
            }
        };
        let size: u64 = deletion.paths.iter().map(|p| transfer::folder_size(p)).sum();
        let paths: Vec<String> = deletion.paths.iter().map(|p| p.display().to_string()).collect();
        let mut text = tr!("В Корзину уйдёт:\n{0}\n({1})\n\nМоды, настройки и миры этой сборки можно будет восстановить из Корзины.", paths.join("\n"), format_size(size));
        if !deletion.official_key.is_empty() {
            text.push_str(tr!("\nУстановка пропадёт и из списка Minecraft Launcher."));
        }
        let name = name.to_string();
        self.confirm(&tr!("Удалить «{0}» с диска?", name), &text, tr!("Удалить"), true, move |app| {
            if game_running(&profile.game_dir()) {
                app.toast(tr!("Закройте игру этой сборки — её файлы сейчас заняты."), 2);
                return;
            }
            std::thread::spawn(move || {
                let result = transfer::delete_pack(&deletion);
                post(move |app| match result {
                    Ok(()) => {
                        app.config.profiles.shift_remove(&name);
                        app.config.normalize();
                        app.results.retain(|(p, _), _| *p != name);
                        app.checked_at.retain(|(p, _)| *p != name);
                        app.save_config();
                        app.open_profile();
                        app.toast(&tr!("Сборка «{0}» удалена в Корзину.", name), 1);
                    }
                    Err(e) => app.toast(&tr!("Не удалось удалить сборку: {0}", format!("{:#}", e)), 3),
                });
            });
        });
    }

    // ------------------------------------------------------------------ Сервер из готовой сборки

    pub fn modpack_server(&mut self, name: &str) {
        let Some(profile) = self.config.profiles.get(name).cloned() else { return };
        let Some(state) = modpack::load_state(&profile.game_dir()) else {
            self.toast(tr!("Сервер собирается из сборок, поставленных из каталога. Для остальных — «Ещё → Сборка для сервера (.zip)»."), 2);
            return;
        };
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        let Some(folder) = rfd::FileDialog::new().set_title(tr!("Пустая папка для сервера «{0}»", name)).set_directory(&home).pick_folder() else {
            return;
        };
        if !modpack::folder_is_empty(&folder) {
            self.toast(&tr!("Папка для сервера должна быть пустой: {0}", folder.display()), 2);
            return;
        }
        let title = name.to_string();
        let (id, cancel) = self.new_job(tr!("Сервер «{0}»", title), None);
        let memory = java::recommended_memory(state["files"].as_array().map(|f| f.len()).unwrap_or(0), None);
        self.queue_work(id, Box::new(move || {
            let client = Client::default();
            let progress = move |done: usize, total: usize, text: &str| {
                let text = text.to_string();
                post(move |app| app.job_progress(id, done, total, text));
            };
            let result = (|| {
                let plan = maint::installed_plan(client.agent(), &state, &config::data_dir().join("modpacks"), &cancel)?;
                let project = state["project_id"].as_str().unwrap_or("");
                server::build_modpack_server(&client, &curseforge::Client::default(), &plan, project, &folder, memory, &progress, &cancel)
            })();
            post(move |app| app.modpack_server_done(id, title, result));
        }));
    }

    fn modpack_server_done(&mut self, id: i32, title: String, result: anyhow::Result<server::ServerResult>) {
        let cancelled = self.job(id).map(|j| j.cancel.load(Ordering::Relaxed)).unwrap_or(false);
        match result {
            Ok(result) => {
                if let Some(job) = self.job(id) {
                    job.state = if result.errors.is_empty() { 2 } else { 3 };
                    job.text = if result.errors.is_empty() { tr!("Готов").into() } else { tr!("Не скачалось файлов: {0}", result.errors.len()) };
                }
                let mut text = if result.official {
                    tr!("Сервер «{0}» готов — официальный серверный пакет автора сборки.", title)
                } else {
                    tr!("Сервер «{0}» готов: модов {1}, убрано только клиентских {2}. Как запустить — в README_SERVER.txt.", title, result.mods, result.client_only.len())
                };
                for error in result.errors.iter().take(3) {
                    text.push('\n');
                    text.push_str(error);
                }
                let folder = result.folder.clone();
                self.toast_with(&text, if result.errors.is_empty() { 1 } else { 2 }, tr!("Открыть папку"), 30, move |_| {
                    ops::open(&folder.display().to_string())
                });
            }
            Err(e) => {
                if let Some(job) = self.job(id) {
                    job.state = 3;
                    job.text = if cancelled { tr!("Отменено").into() } else { format!("{e:#}") };
                }
                if !cancelled {
                    self.toast(&tr!("Сервер «{0}» не собран: {1}", title, format!("{:#}", e)), 3);
                }
            }
        }
        self.refresh_jobs();
    }

    // ------------------------------------------------------------------ Строка сборки

    #[allow(clippy::too_many_arguments)]
    fn text_dialog(&mut self, mode: TextMode, caption: &str, title: &str, text: &str, value: &str, check: &str, checked: bool, ok: &str) {
        let ui = ui_of(self);
        ui.set_td_read_only(!matches!(mode, TextMode::Import | TextMode::GithubLink(_)));
        ui.set_td_caption(caption.into());
        ui.set_td_title(title.into());
        ui.set_td_text(text.into());
        ui.set_td_value(value.into());
        ui.set_td_check_text(check.into());
        ui.set_td_checked(checked);
        ui.set_td_ok_text(ok.into());
        ui.set_td_error(SharedString::new());
        ui.set_td_visible(true);
        self.tools.text = Some(mode);
    }

    fn share_data(&mut self, strict: bool) -> Option<Value> {
        let profile = self.config.profile().clone();
        let data = exporters::share_data(&self.mod_entries(), &profile.game_version, &profile.loader, strict);
        if data["mods"].as_object().is_none_or(|m| m.is_empty()) {
            self.toast(tr!("Нет модов из каталогов — сначала проверьте обновления."), 2);
            return None;
        }
        Some(data)
    }

    pub fn share_open(&mut self) {
        let Some(data) = self.share_data(false) else { return };
        let count = data["mods"].as_object().map(|m| m.len()).unwrap_or(0);
        let text = tr!("Модов: {0}. Отправьте строку другу — он вставит её в «Ещё → Импортировать строку сборки» (в этой программе или в Python-версии).", count);
        let value = exporters::encode_share(&data);
        self.text_dialog(
            TextMode::Share(data),
            tr!("Поделиться списком модов"),
            &self.config.current_profile.clone(),
            &text,
            &value,
            tr!("Закрепить текущие версии — получатель поставит точно такие же"),
            false,
            "",
        );
    }

    pub fn server_json_open(&mut self) {
        let Some(data) = self.share_data(false) else { return };
        let value = serde_json::to_string_pretty(&data).unwrap_or_default();
        self.text_dialog(
            TextMode::ServerJson(data),
            tr!("JSON для сервера"),
            &self.config.current_profile.clone(),
            tr!("Список модов сборки для сервера: клиенты скачают их по этому файлу."),
            &value,
            tr!("Закрепить текущие версии — клиенты скачают точно такие же"),
            false,
            tr!("Сохранить…"),
        );
    }

    pub fn import_open(&mut self) {
        let clipboard = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
        let value = if exporters::decode_share(&clipboard).is_ok() { clipboard } else { String::new() };
        self.import_open_with(&value);
    }

    /// Импорт с готовой строкой (ссылка `modupdater://import/…`).
    pub fn import_open_with(&mut self, value: &str) {
        self.text_dialog(
            TextMode::Import,
            tr!("Импорт сборки"),
            tr!("Строка сборки"),
            tr!("Вставьте строку, которой с вами поделились, или адрес JSON-файла сборки (http…). Моды поставятся в текущую сборку."),
            value,
            tr!("Точные версии, если автор их закрепил"),
            true,
            tr!("Найти моды"),
        );
    }

    // ------------------------------------------------------------------ GitHub

    /// «Указать страницу на GitHub…»: мод, которого нет в каталогах, будет обновляться из выпусков репозитория.
    pub fn github_link_open(&mut self, e: &ModEntry) {
        let key = github::entry_link_key(e);
        let current = github::load_links()
            .get(&key)
            .filter(|r| !r.is_empty())
            .cloned()
            .or_else(|| e.project_id.as_deref().filter(|p| github::is_github(p)).map(|p| github::repo_of(p).to_string()))
            .or_else(|| github::repo_from_urls(&e.jar_urls));
        self.text_dialog(
            TextMode::GithubLink(key),
            tr!("Страница на GitHub"),
            &e.name.clone(),
            tr!("Вставьте адрес репозитория мода (https://github.com/владелец/репозиторий). \
             Программа будет брать обновления из его выпусков (Releases), как с Modrinth."),
            &current.map(|r| github::page_url(&r)).unwrap_or_default(),
            "",
            false,
            tr!("Связать"),
        );
    }

    /// «Отвязать от GitHub»: и по ссылке из метаданных мода больше не искать.
    pub fn github_unlink(&mut self, e: &ModEntry) {
        match github::set_link(&github::entry_link_key(e), Some("")) {
            Ok(()) => {
                self.toast(&tr!("«{0}» больше не проверяется на GitHub", e.name), 1);
                self.check();
            }
            Err(err) => self.toast(&tr!("Не удалось сохранить: {0}", format!("{:#}", err)), 3),
        }
    }

    /// Окно названия нового набора модов.
    pub(crate) fn preset_name_open(&mut self) {
        let ui = ui_of(self);
        self.tools.text = Some(TextMode::PresetName);
        ui.set_td_caption(tr!("Новый набор").into());
        ui.set_td_title(tr!("Название набора").into());
        ui.set_td_text(tr!("Например, «Для записи видео» или «Слабый ПК». В набор попадут моды, которые сейчас включены; набор с тем же названием перезапишется.").into());
        ui.set_td_value(SharedString::new());
        ui.set_td_read_only(false);
        ui.set_td_check_text(SharedString::new());
        ui.set_td_ok_text(tr!("Сохранить").into());
        ui.set_td_error(SharedString::new());
        ui.set_td_visible(true);
    }

    /// Отчёт в окне с текстом: его можно прочитать и скопировать.
    pub(crate) fn show_report(&mut self, caption: &str, title: &str, text: &str, value: &str) {
        let ui = ui_of(self);
        self.tools.text = Some(TextMode::Report);
        ui.set_td_caption(caption.into());
        ui.set_td_title(title.into());
        ui.set_td_text(text.into());
        ui.set_td_value(value.into());
        ui.set_td_read_only(true);
        ui.set_td_check_text(SharedString::new());
        ui.set_td_ok_text(SharedString::new());
        ui.set_td_error(SharedString::new());
        ui.set_td_visible(true);
    }

    pub fn text_check_toggled(&mut self, checked: bool) {
        let ui = ui_of(self);
        match self.tools.text.as_mut() {
            Some(TextMode::Share(data)) => {
                data["strict"] = checked.into();
                ui.set_td_value(exporters::encode_share(data).into());
            }
            Some(TextMode::ServerJson(data)) => {
                data["strict"] = checked.into();
                ui.set_td_value(serde_json::to_string_pretty(data).unwrap_or_default().into());
            }
            _ => {}
        }
    }

    pub fn text_copy(&mut self) {
        let value = ui_of(self).get_td_value().to_string();
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(value)) {
            Ok(()) => self.toast(tr!("Скопировано"), 1),
            Err(e) => self.toast(&tr!("Не удалось скопировать: {0}", e), 3),
        }
    }

    pub fn text_cancel(&mut self) {
        self.tools.text = None;
        ui_of(self).set_td_visible(false);
    }

    pub fn text_ok(&mut self) {
        let ui = ui_of(self);
        match self.tools.text.take() {
            Some(TextMode::ServerJson(data)) => {
                ui.set_td_visible(false);
                let Some(path) = save_dialog(tr!("Сохранить JSON для сервера"), "modpack.json", ("JSON", &["json"])) else { return };
                match exporters::save_server_json(&path, &data) {
                    Ok(()) => self.toast(&tr!("Файл сохранён: {0}", path.display()), 1),
                    Err(e) => self.toast(&tr!("Не удалось сохранить файл: {0}", format!("{:#}", e)), 3),
                }
            }
            Some(TextMode::Import) => {
                let text = ui.get_td_value().trim().to_string();
                let exact = ui.get_td_checked();
                self.tools.text = Some(TextMode::Import);
                if text.is_empty() {
                    return;
                }
                ui.set_td_error(tr!("Ищем совместимые версии…").into());
                let profile = self.config.profile().clone();
                let installed: HashSet<String> = self.mod_entries().iter().filter_map(|e| e.project_id.clone()).collect();
                std::thread::spawn(move || {
                    let result = (|| {
                        let data = if text.to_lowercase().starts_with("http://") || text.to_lowercase().starts_with("https://") {
                            Client::default().agent().get(&text).call()?.into_json::<Value>()?
                        } else {
                            exporters::decode_share(&text)?
                        };
                        let request = exporters::parse_share(&data)?;
                        let found = resolve_import(&request, &profile, exact, &installed);
                        Ok::<_, anyhow::Error>((request, found))
                    })();
                    post(move |app| app.import_resolved(result));
                });
            }
            Some(TextMode::GithubLink(key)) => {
                let text = ui.get_td_value().trim().to_string();
                let Some(repo) = github::parse_repo(&text) else {
                    ui.set_td_error(tr!("Не похоже на адрес репозитория: нужна ссылка вида https://github.com/владелец/репозиторий").into());
                    self.tools.text = Some(TextMode::GithubLink(key));
                    return;
                };
                self.text_cancel();
                match github::set_link(&key, Some(&repo)) {
                    Ok(()) => {
                        self.toast(&tr!("Мод связан с {0} — проверяю выпуски на GitHub…", repo), 1);
                        self.check();
                    }
                    Err(e) => self.toast(&tr!("Не удалось сохранить связь: {0}", format!("{:#}", e)), 3),
                }
            }
            Some(TextMode::PresetName) => {
                let name = ui.get_td_value().trim().replace('\n', " ");
                if name.is_empty() {
                    ui.set_td_error(tr!("Введите название набора.").into());
                    self.tools.text = Some(TextMode::PresetName);
                    return;
                }
                self.text_cancel();
                self.preset_save(&name);
            }
            other => {
                self.tools.text = other;
                self.text_cancel();
            }
        }
    }

    fn import_resolved(&mut self, result: anyhow::Result<(exporters::ImportRequest, ImportFound)>) {
        let ui = ui_of(self);
        let (request, found) = match result {
            Ok(found) => found,
            Err(e) => {
                ui.set_td_error(tr!("Не удалось прочитать строку: {0}", format!("{:#}", e)).into());
                return;
            }
        };
        self.text_cancel();
        let profile = self.config.profile().clone();
        if found.items.is_empty() {
            let text = if found.already > 0 {
                tr!("Все моды из строки уже стоят в этой сборке.").to_string()
            } else {
                tr!("Не нашлось версий модов для Minecraft {0} · {1}.", profile.game_version, profile.loader)
            };
            self.toast(&text, 2);
            return;
        }
        let Some(dir) = self.content_dir_for(Content::Mods) else {
            self.toast(tr!("У сборки не указана папка игры"), 3);
            return;
        };
        let mut text = tr!("Найдено модов: {0} из {1}.", found.items.len(), request.mods.len());
        if found.already > 0 {
            text.push_str(&tr!(" Уже стоят: {0}.", found.already));
        }
        if !found.missing.is_empty() {
            text.push_str(&tr!(" Нет версии для этой игры: {0}.", names_list(&found.missing, 6)));
        }
        if request.game_version != profile.game_version || request.loader != profile.loader {
            text.push_str(&tr!("\n\nСтрока сделана для Minecraft {0} ({1}), а у этой сборки {2} ({3}) — поставятся версии под вашу.", request.game_version, request.loader, profile.game_version, profile.loader));
        }
        let ImportFound { items, names, .. } = found;
        self.confirm(&tr!("Установить {0} модов в «{1}»?", items.len(), self.config.current_profile), &text, tr!("Установить"), false, move |app| {
            app.install_items(items, names, dir);
        });
    }

    /// Ставит готовый список версий в папку одной операцией (её можно откатить).
    fn install_items(&mut self, items: Vec<(String, Version)>, names: Vec<String>, dir: PathBuf) {
        let profile_name = self.config.current_profile.clone();
        self.log(&tr!("Импорт сборки: {0} модов → {1}", items.len(), dir.display()));
        self.toast(&tr!("Ставим модов: {0}…", items.len()), 0);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let dl = self.track(&tr!("Импорт в «{0}»", profile_name), "mods", cancel.clone());
        std::thread::spawn(move || {
            let client = Client::default();
            let outcomes = mmu_core::downloads::with_job(Some(dl.clone()), || {
                catalog::install(client.agent(), &items, &names, &dir, &|_, _, _| {}, &cancel)
            });
            crate::downloads::finish_outcomes(&dl, &outcomes, false);
            post(move |app| {
                let ok = outcomes.iter().filter(|o| o.is_ok()).count();
                let failed: Vec<String> =
                    names.iter().zip(&outcomes).filter(|(_, o)| !o.is_ok()).map(|(n, _)| n.clone()).collect();
                if failed.is_empty() {
                    app.toast(&tr!("Установлено модов: {0}", ok), 1);
                } else {
                    app.toast(&tr!("Установлено: {0}. Не удалось: {1}", ok, names_list(&failed, 6)), 3);
                }
                if app.config.current_profile == profile_name {
                    app.forget_results();
                    app.reread();
                }
            });
        });
    }

    // ------------------------------------------------------------------ Экспорт

    pub fn export_mrpack(&mut self) {
        let profile = self.config.profile().clone();
        let entries = self.mod_entries();
        let name = self.config.current_profile.clone();
        self.toast(tr!("Узнаём версию загрузчика…"), 0);
        std::thread::spawn(move || {
            let version = loader_version_or_latest(Client::default().agent(), &profile);
            post(move |app| {
                if version.is_empty() {
                    app.toast(&tr!("Не удалось определить версию загрузчика {0} для {1}.", profile.loader, profile.game_version), 3);
                    return;
                }
                let (index, skipped) = exporters::mrpack_index(&entries, &profile.game_version, &profile.loader, &version, &name);
                if !skipped.is_empty() {
                    app.toast(&tr!("Не попадут в .mrpack (формат поддерживает только Modrinth): {0}", names_list(&skipped, 6)), 2);
                }
                let count = index["files"].as_array().map(|f| f.len()).unwrap_or(0);
                if count == 0 {
                    app.toast(tr!("Нет модов с Modrinth — сначала проверьте обновления."), 2);
                    return;
                }
                let Some(path) = save_dialog(tr!("Сохранить .mrpack"), &format!("{}.mrpack", modpack::safe_name(&name)), ("Modrinth Modpack", &["mrpack"])) else {
                    return;
                };
                match exporters::write_mrpack(&path, &index) {
                    Ok(()) => app.toast(&tr!("Сборка ({0} модов) сохранена в {1}", count, path.display()), 1),
                    Err(e) => app.toast(&tr!("Не удалось сохранить файл: {0}", format!("{:#}", e)), 3),
                }
            });
        });
    }

    pub fn export_curseforge(&mut self) {
        let name = self.config.current_profile.clone();
        let Some(path) = save_dialog(tr!("Сохранить сборку CurseForge"), &format!("{}.zip", modpack::safe_name(&name)), ("CurseForge Modpack", &["zip"])) else {
            return;
        };
        let profile = self.config.profile().clone();
        let entries = self.mod_entries();
        self.toast(tr!("Собираем сборку CurseForge…"), 0);
        std::thread::spawn(move || {
            let cf = curseforge::Client::default();
            let version = loader_version_or_latest(cf.agent(), &profile);
            let result = exporters::curseforge_export(
                &cf,
                &path,
                &entries,
                &profile.game_dir(),
                &name,
                &profile.game_version,
                &profile.loader,
                &version,
            );
            post(move |app| match result {
                Ok((linked, embedded)) => app.toast_with(
                    &tr!("Сборка CurseForge сохранена: модов по ссылке — {0}, внутри архива — {1}.", linked, embedded),
                    1,
                    tr!("Показать"),
                    15,
                    move |_| ops::show_in_explorer(&path),
                ),
                Err(e) => app.toast(&tr!("Не удалось собрать архив: {0}", format!("{:#}", e)), 3),
            });
        });
    }

    pub fn export_server_pack(&mut self) {
        let entries = self.mod_entries();
        let (for_server, client_only) = server::split_entries(&entries);
        if for_server.is_empty() && client_only.is_empty() {
            self.toast(tr!("В сборке нет включённых модов."), 2);
            return;
        }
        let paths: Vec<PathBuf> = for_server.iter().map(|e| e.path.clone()).collect();
        let skipped: Vec<String> = client_only.iter().map(|e| if e.name.is_empty() { e.file_name.clone() } else { e.name.clone() }).collect();
        let mut text = tr!("В архив войдут модов: {0}, настройки (config) и сервер загрузчика со скриптами запуска.", paths.len());
        if skipped.is_empty() {
            text.push_str(tr!(" Модов «только для клиента» не нашлось (если проверки ещё не было, о сторонах модов ничего не известно)."));
        } else {
            text.push_str(&tr!("\n\nНе войдут (только для клиента): {0}.", names_list(&skipped, 10)));
        }
        let name = self.config.current_profile.clone();
        let profile = self.config.profile().clone();
        self.confirm(tr!("Сборка для сервера"), &text, tr!("Сохранить…"), false, move |app| {
            let Some(path) = save_dialog(tr!("Сохранить сборку для сервера"), &format!("{}-server.zip", modpack::safe_name(&name)), ("ZIP", &["zip"])) else {
                return;
            };
            app.toast(tr!("Собираем сборку для сервера…"), 0);
            let memory = java::recommended_memory(paths.len(), None);
            std::thread::spawn(move || {
                let client = Client::default();
                let version = loader_version_or_latest(client.agent(), &profile);
                let result = server::build_pack(
                    client.agent(),
                    &path,
                    &paths,
                    &profile.game_dir(),
                    &profile.game_version,
                    &profile.loader,
                    &version,
                    memory,
                    &skipped,
                    &|_| {},
                );
                post(move |app| match result {
                    Ok(result) => {
                        for warning in &result.warnings {
                            app.toast(warning, 2);
                        }
                        let path = result.path.clone();
                        app.toast_with(
                            &tr!("Сборка для сервера готова: {0} модов. Как запустить — в README_SERVER.txt.", result.mods),
                            1,
                            tr!("Показать"),
                            12,
                            move |_| ops::show_in_explorer(&path),
                        );
                    }
                    Err(e) => app.toast(&tr!("Не удалось собрать архив: {0}", format!("{:#}", e)), 3),
                });
            });
        });
    }
}

/// Что нашлось по строке сборки.
pub(crate) struct ImportFound {
    items: Vec<(String, Version)>,
    names: Vec<String>,
    missing: Vec<String>,
    already: usize,
}

/// Версии модов из строки под игру и загрузчик сборки: точная (если просили и она подходит) или новейшая.
fn resolve_import(request: &exporters::ImportRequest, profile: &Profile, exact: bool, installed: &HashSet<String>) -> ImportFound {
    let sources = Sources::default();
    let loaders = Content::Mods.loaders(profile.loader());
    let ids: Vec<String> = request.mods.iter().map(|(p, _)| p.clone()).collect();
    let projects = sources.projects(&ids).unwrap_or_default();
    let title = |id: &str| projects.get(id).map(|p| p.title.clone()).unwrap_or_else(|| id.to_string());
    let todo: Vec<&(String, String)> = request.mods.iter().filter(|(p, _)| !installed.contains(p)).collect();
    let already = request.mods.len() - todo.len();
    let found: Vec<Option<Version>> = std::thread::scope(|s| {
        let handles: Vec<_> = todo
            .chunks(todo.len().div_ceil(4).max(1))
            .map(|chunk| {
                let (sources, loaders) = (&sources, &loaders);
                s.spawn(move || {
                    chunk
                        .iter()
                        .map(|(pid, wanted)| {
                            let versions = sources.versions(pid, &profile.game_version, loaders).ok()?;
                            let pinned = (exact && request.strict && !wanted.is_empty())
                                .then(|| versions.iter().find(|v| v.version_number == *wanted).cloned())
                                .flatten();
                            let types = profile.channel().version_types();
                            pinned.or_else(|| {
                                versions.into_iter().find(|v| types.contains(&v.version_type.as_str()) || v.version_type.is_empty())
                            })
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut out = ImportFound { items: Vec::new(), names: Vec::new(), missing: Vec::new(), already };
    for ((pid, _), version) in todo.iter().map(|x| (*x).clone()).zip(found) {
        match version.filter(|v| v.primary_file().is_some_and(|f| !f.url.is_empty())) {
            Some(version) => {
                out.names.push(title(&pid));
                out.items.push((pid, version));
            }
            None => out.missing.push(title(&pid)),
        }
    }
    out
}
