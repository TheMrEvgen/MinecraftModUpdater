//! Обслуживание сборки в окне: проверка на вирусы и целостности, очистка бэкапов, клонирование и сравнение
//! сборок, перенос настроек игры, подсказка о лишних библиотеках.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mmu_core::content::Content;
use mmu_core::maintenance::{self, OptionsCategory};
use mmu_core::model::ModEntry;
use mmu_core::{malware, ops, scan, tr, transaction};
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, App};
use crate::ChoiceItem;

/// Что открыто в окне выбора.
pub(crate) enum Choice {
    /// Клонирование сборки: имя исходной
    Clone { source: String, saves: bool },
    /// Перенос настроек игры в сборку `target` из одной из `sources`
    Options { target: String, sources: Vec<String>, checked: Vec<bool> },
    /// Переход на другую версию игры
    Migrate(crate::migrate::Migration),
    /// Моды оптимизации к установке
    Speedup { items: Vec<mmu_core::migrate::Candidate>, checked: Vec<bool> },
}

#[derive(Default)]
pub struct MaintState {
    /// Папки, проверенные на вирусы в этом сеансе (автоматически — раз за сеанс)
    malware_checked: HashSet<PathBuf>,
    /// Сборки, о лишних библиотеках которых уже сказали в этом сеансе
    unused_told: HashSet<String>,
    pub(crate) choice: Option<Choice>,
    /// Выпуски Minecraft, новые первыми (загружаются раз за сеанс)
    pub(crate) releases: Vec<String>,
    /// Окно «Моды во всех сборках»
    pub(crate) packs: crate::all_packs::PacksState,
    /// Обновления при прошлом запуске программы по сборкам (точка отсчёта для `is:new`)
    seen_baseline: std::collections::HashMap<String, Option<std::collections::HashMap<String, String>>>,
}

/// Найденное в одном файле: путь, вирус ли, пояснения.
struct MalwareFile {
    path: PathBuf,
    malware: bool,
    details: String,
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn names(paths: &[PathBuf], limit: usize) -> String {
    let mut text: Vec<String> = paths.iter().take(limit).map(|p| format!("• {}", file_name(p))).collect();
    if paths.len() > limit {
        text.push(tr!("…и ещё {0}", paths.len() - limit));
    }
    text.join("\n")
}

/// Папка для копии сборки: рядом с исходной, «<имя>-copy» (занято — с номером).
fn clone_target(source: &Path) -> PathBuf {
    let parent = source.parent().unwrap_or(source);
    let base = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "minecraft".into());
    let mut candidate = parent.join(format!("{base}-copy"));
    let mut n = 2;
    while candidate.exists() {
        candidate = parent.join(format!("{base}-copy{n}"));
        n += 1;
    }
    candidate
}

/// «Хранить бэкапы операций»: дней (0 — всегда)
const BACKUP_DAYS: [i64; 4] = [7, 30, 90, 0];
/// «Место под бэкапы одной папки»: МБ (0 — без ограничения)
const BACKUP_MB: [i64; 4] = [256, 1024, 4096, 0];

/// Копия Python-версии, оставшаяся после перехода: (файл, версия). Самая новая, если их несколько.
fn python_backup() -> Option<(PathBuf, String)> {
    let folder = mmu_core::config::python_data_dir()?.join("python_version");
    let mut found: Vec<(PathBuf, String)> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let version = name.strip_prefix("ModUpdater-")?.strip_suffix(".exe")?.to_string();
            Some((e.path(), version))
        })
        .collect();
    found.sort_by_key(|(p, _)| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    found.pop()
}

impl App {
    // ------------------------------------------------------------------ Вирусы

    /// Проверка jar-файлов сборки: автоматически — раз за сеанс после чтения папки, по кнопке — заново все.
    pub fn malware_scan(&mut self, manual: bool) {
        let Some(dir) = self.content_dir_for(Content::Mods) else { return };
        if !self.maint.malware_checked.insert(dir.clone()) && !manual {
            return;
        }
        let paths = malware::jar_files(&dir);
        if paths.is_empty() && !manual {
            return;
        }
        if manual {
            self.toast(tr!("Проверяем моды на вирусы…"), 0);
        }
        std::thread::spawn(move || {
            let result = malware::scan_folder(&paths, Some(malware::default_cache_path()), manual, &|_, _| {});
            post(move |app| app.malware_done(result, manual, dir));
        });
    }

    fn malware_done(&mut self, result: malware::ScanResult, manual: bool, dir: PathBuf) {
        for f in &result.findings {
            self.log(&tr!("Проверка на вирусы: {0} — {1} ({2})", file_name(&f.path), f.detail, f.member));
        }
        let files: Vec<MalwareFile> = result
            .by_file()
            .into_iter()
            .map(|(path, items)| {
                let mut details: Vec<&str> = Vec::new();
                for f in &items {
                    if !details.contains(&f.detail.as_str()) {
                        details.push(&f.detail);
                    }
                }
                let details: String = details.join("; ").chars().take(220).collect();
                MalwareFile { path, malware: items.iter().any(|f| f.severity == malware::Severity::Malware), details }
            })
            .collect();
        if !result.system.is_empty() {
            let text = tr!("Найдены следы вируса fractureiser — он крадёт пароли, токены Discord и Microsoft:\n\n{0}\n\nНе запускайте Minecraft, пока не выполните инструкцию по очистке, и смените пароли с другого устройства.", result.system.join("\n"));
            self.confirm_or(
                tr!("Компьютер заражён"),
                &text,
                tr!("Открыть инструкцию"),
                move |app| {
                    ops::open(malware::INFO_URL);
                    if !files.is_empty() {
                        app.show_malware(files, dir);
                    }
                },
                |_| {},
            );
            return;
        }
        if files.is_empty() {
            if manual {
                self.toast(&tr!("Проверено файлов: {0} — вирусов не найдено.", result.checked), 1);
            }
            return;
        }
        if !result.has_malware() && !manual {
            // Только подозрительное — не прерываем, а предлагаем посмотреть
            let text = tr!("В модах есть подозрительный код: {0}.", files.len());
            self.toast_with(&text, 2, tr!("Подробнее"), 15, move |app| app.show_malware(files, dir));
            return;
        }
        self.show_malware(files, dir);
    }

    fn show_malware(&mut self, files: Vec<MalwareFile>, dir: PathBuf) {
        let malware = files.iter().any(|f| f.malware);
        let rows: Vec<String> = files
            .iter()
            .take(8)
            .map(|f| {
                let kind = if f.malware { tr!("вирус") } else { tr!("подозрительно") };
                format!("• {} — {kind}: {}", file_name(&f.path), f.details)
            })
            .collect();
        let intro = if malware {
            tr!("В этих модах найден код вируса fractureiser. Уберите их и не запускайте игру с ними.")
        } else {
            tr!("В этих модах в коде спрятаны адреса — так делают вирусы, но иногда и обычные моды. Если мод скачан не с Modrinth или CurseForge, лучше его убрать.")
        };
        let title = if malware { tr!("Опасные моды") } else { tr!("Подозрительные моды") };
        let paths: Vec<PathBuf> = files.into_iter().map(|f| f.path).collect();
        self.confirm(title, &format!("{intro}\n\n{}", rows.join("\n")), tr!("Убрать в бэкап"), malware, move |app| {
            app.move_to_backup(&dir, paths);
        });
    }

    /// Убирает файлы из папки в бэкап одной операцией; уведомление с отменой.
    fn move_to_backup(&mut self, dir: &Path, paths: Vec<PathBuf>) {
        if crate::tools::game_running(dir.parent().unwrap_or(dir)) {
            self.toast(tr!("Закройте игру: пока она запущена, Windows не даёт трогать файлы модов."), 2);
            return;
        }
        let (removed, errors) = ops::remove(dir, &paths);
        let dir = dir.to_path_buf();
        let undo_dir = dir.clone();
        let text = if errors.is_empty() {
            tr!("Убрано в бэкап: {0}", removed.len())
        } else {
            tr!("Убрано в бэкап: {0}. Не удалось: {1}", removed.len(), errors.join("; "))
        };
        self.toast_with(&text, if errors.is_empty() { 1 } else { 3 }, tr!("Отменить"), 9, move |app| {
            if let Some(last) = transaction::list(&undo_dir).into_iter().next() {
                let errors = transaction::rollback(&undo_dir, &last);
                if !errors.is_empty() {
                    app.toast(&tr!("Откат с ошибками: {0}", errors.join("; ")), 3);
                }
            }
            app.forget_results();
            app.reread();
        });
        if Some(&dir) == self.content_dir().as_ref() {
            self.forget_results();
            self.reread();
        }
    }

    // ------------------------------------------------------------------ Целостность и бэкапы

    pub fn integrity_check(&mut self) {
        let Some(dir) = self.content_dir() else { return };
        let result = maintenance::check_integrity(&dir, self.content);
        if result.is_clean() {
            self.toast(tr!("Битых и недокачанных файлов нет."), 1);
            return;
        }
        let mut parts = Vec::new();
        if !result.broken.is_empty() {
            parts.push(tr!("Не открываются (игра на них упадёт):\n{0}", names(&result.broken, 8)));
        }
        if !result.empty.is_empty() {
            parts.push(tr!("Пустые:\n{0}", names(&result.empty, 8)));
        }
        if !result.partial.is_empty() {
            parts.push(tr!("Остатки прерванной загрузки:\n{0}", names(&result.partial, 8)));
        }
        let text = format!("{}\n\n{}", parts.join("\n\n"), tr!("Файлы уберутся в бэкап; потом скачайте моды заново кнопкой «Проверить»."));
        let paths = result.all();
        self.confirm(tr!("Найдены повреждённые файлы"), &text, tr!("Убрать в бэкап"), false, move |app| app.move_to_backup(&dir, paths));
    }

    /// Удаляет старые бэкапы по настройкам «хранить дней» и «не больше МБ». `manual` — с уведомлением.
    pub fn prune_backups(&mut self, manual: bool) {
        let Some(dir) = self.content_dir().filter(|d| d.is_dir()) else { return };
        let days = self.config.setting_i64("backup_max_days", 30).max(0) as u64;
        let megabytes = self.config.setting_i64("backup_max_mb", 1024).max(0) as u64;
        std::thread::spawn(move || {
            let removed = maintenance::prune_backups(&dir, Some(days), Some(megabytes * 1024 * 1024), 1);
            let usage = maintenance::backups_usage(&dir);
            post(move |app| {
                if removed > 0 {
                    app.log(&tr!("Очистка бэкапов {0}: удалено {1}.", dir.display(), removed));
                }
                if manual {
                    let text = if removed > 0 {
                        tr!("Удалено старых бэкапов: {0}. Осталось {1}.", removed, mmu_core::view::format_size(usage.total()))
                    } else {
                        tr!("Нечего удалять — всё в пределах лимитов ({0}).", mmu_core::view::format_size(usage.total()))
                    };
                    app.toast(&text, if removed > 0 { 1 } else { 0 });
                    app.refresh_history();
                    app.load_data_settings();
                }
            });
        });
    }

    // ------------------------------------------------------------------ Настройки: данные и возврат на прежнюю версию

    /// Карточка «Данные» и кнопка возврата на прежнюю версию в «Настройках».
    pub(crate) fn load_data_settings(&self) {
        let ui = ui_of(self);
        let days = self.config.setting_i64("backup_max_days", 30);
        let megabytes = self.config.setting_i64("backup_max_mb", 1024);
        ui.set_backup_days_index(BACKUP_DAYS.iter().position(|d| *d == days).unwrap_or(1) as i32);
        ui.set_backup_mb_index(BACKUP_MB.iter().position(|m| *m == megabytes).unwrap_or(1) as i32);
        let text = self
            .content_dir()
            .filter(|d| d.is_dir())
            .map(|dir| {
                let usage = maintenance::backups_usage(&dir);
                tr!(
                    "Бэкапы папки {0} занимают {1} (операции {2}, снимки {3}).",
                    self.content.folder(),
                    mmu_core::view::format_size(usage.total()),
                    mmu_core::view::format_size(usage.transactions),
                    mmu_core::view::format_size(usage.snapshots)
                )
            })
            .unwrap_or_default();
        ui.set_backups_text(text.into());
        let python = python_backup()
            .map(|(_, version)| tr!("Прежняя версия {0} сохранена — на неё можно вернуться в любой момент.", version))
            .unwrap_or_default();
        ui.set_python_backup(python.into());
    }

    pub fn set_backup_days(&mut self, index: usize) {
        self.config.set_setting("backup_max_days", BACKUP_DAYS.get(index).copied().unwrap_or(30));
        self.save_config();
    }

    pub fn set_backup_mb(&mut self, index: usize) {
        self.config.set_setting("backup_max_mb", BACKUP_MB.get(index).copied().unwrap_or(1024));
        self.save_config();
    }

    pub fn settings_export(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title(tr!("Экспорт настроек"))
            .set_file_name("mod-updater-settings.json")
            .add_filter("JSON", &["json"])
            .save_file()
        else {
            return;
        };
        match self.config.export_to(&path) {
            Ok(()) => self.toast(&tr!("Настройки сохранены в {0}", file_name(&path)), 1),
            Err(e) => self.toast(&tr!("Не удалось сохранить файл: {0}", format!("{e:#}")), 3),
        }
    }

    pub fn settings_import(&mut self) {
        let Some(path) = rfd::FileDialog::new().set_title(tr!("Импорт настроек")).add_filter("JSON", &["json"]).pick_file() else { return };
        let imported = match mmu_core::config::Config::import_from(&path) {
            Ok(config) => config,
            Err(e) => {
                self.toast(&format!("{e:#}"), 2);
                return;
            }
        };
        let text = tr!(
            "В файле {0} сборок, {1} заметок, {2} избранных.\n\nЗаменить текущие настройки или добавить сборки и заметки к имеющимся?",
            imported.profiles.len(),
            imported.mod_notes.len(),
            imported.favorites.len()
        );
        let replace = imported.clone();
        self.confirm3(
            tr!("Импорт настроек"),
            &text,
            tr!("Добавить"),
            tr!("Заменить всё"),
            move |app| {
                app.config.merge_from(imported);
                app.after_import();
            },
            move |app| {
                let keep_current = app.config.current_profile.clone();
                let extra_window = app.config.extra.get("window").cloned();
                app.config = replace;
                if let Some(window) = extra_window {
                    app.config.extra.insert("window".into(), window);
                }
                if app.config.profiles.contains_key(&keep_current) {
                    app.config.current_profile = keep_current;
                }
                app.config.normalize();
                app.after_import();
            },
        );
    }

    fn after_import(&mut self) {
        self.save_config();
        self.forget_results();
        self.refresh_profiles();
        self.apply_theme();
        self.open_profile();
        self.toast(tr!("Настройки импортированы."), 1);
    }

    /// Возврат на Python-версию: её копия встаёт на место этой программы, Python-версия запускается, эта закрывается.
    pub fn return_python(&mut self) {
        let Some((backup, version)) = python_backup() else { return };
        let text = tr!("Программа закроется, и запустится версия {0} — со всеми теми же сборками и настройками. Перейти на новую версию можно будет снова из её окна предложения.", version);
        self.confirm(tr!("Вернуться на прежнюю версию?"), &text, tr!("Вернуться"), false, move |app| {
            let result = (|| -> anyhow::Result<PathBuf> {
                let current = std::env::current_exe()?;
                let staged = mmu_core::self_update::downloads_folder().join(format!("ModUpdater-{version}.exe"));
                std::fs::create_dir_all(staged.parent().unwrap_or(Path::new(".")))?;
                std::fs::copy(&backup, &staged)?; // Копия в папке настроек остаётся
                mmu_core::self_update::replace_executable(&staged, &current)?;
                Ok(current)
            })();
            match result {
                Ok(exe) => {
                    // Python-версия не предлагает снова ту же версию на Rust
                    app.config.set_setting("rust_offer_skip", env!("CARGO_PKG_VERSION"));
                    app.save_config();
                    crate::instance::stop();
                    match std::process::Command::new(&exe).spawn() {
                        Ok(_) => {
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => app.toast(&tr!("Прежняя версия на месте, но не запустилась ({0}) — откройте программу заново", e), 3),
                    }
                }
                Err(e) => app.toast(&tr!("Не удалось вернуть прежнюю версию: {0}", format!("{e:#}")), 3),
            }
        });
    }

    // ------------------------------------------------------------------ Лишние библиотеки

    /// После проверки: один раз за сеанс сказать, что нашлись лишние библиотеки.
    pub(crate) fn tell_unused(&mut self) {
        let count = self.entries.iter().filter(|e| e.unused.is_some()).count();
        let name = self.config.current_profile.clone();
        if count == 0 || !self.maint.unused_told.insert(name) {
            return;
        }
        let text = tr!("Похоже, лишних библиотек: {0} — ни один мод сборки их не использует.", count);
        self.toast_with(&text, 0, tr!("Показать"), 12, |app| {
            ui_of(app).set_query("is:unused".into());
            app.set_query("is:unused");
        });
    }

    // ------------------------------------------------------------------ Наборы модов

    /// Наборы текущей сборки: название → ключи включённых модов (`profile["presets"]`, как у Python-версии).
    fn presets(&self) -> Vec<(String, Vec<String>)> {
        self.config
            .profile()
            .extra
            .get("presets")
            .and_then(|v| v.as_object())
            .map(|m| m.iter().map(|(k, v)| (k.clone(), serde_json::from_value(v.clone()).unwrap_or_default())).collect())
            .unwrap_or_default()
    }

    fn save_presets(&mut self, presets: Vec<(String, Vec<String>)>) {
        let map: serde_json::Map<String, serde_json::Value> =
            presets.into_iter().map(|(k, v)| (k, serde_json::to_value(v).unwrap_or_default())).collect();
        self.config.profile_mut().extra.insert("presets".into(), serde_json::Value::Object(map));
        self.save_config();
        self.refresh_presets();
    }

    /// Чип «Набор» на странице модов: список наборов и применённый (включены ровно его моды).
    pub(crate) fn refresh_presets(&self) {
        let ui = ui_of(self);
        let mods = self.content == Content::Mods && self.entries.iter().any(|e| e.has_file());
        let presets = self.presets();
        let current = maintenance::enabled_keys(&self.entries);
        let active = presets.iter().position(|(_, keys)| {
            let mut keys = keys.clone();
            keys.sort();
            keys == current
        });
        let names: Vec<SharedString> = presets.iter().map(|(n, _)| n.as_str().into()).collect();
        ui.set_presets(ModelRc::new(VecModel::from(names)));
        ui.set_preset_active(active.map(|i| i as i32).unwrap_or(-1));
        ui.set_presets_visible(mods);
    }

    pub fn preset_action(&mut self, action: &str, index: i32) {
        let presets = self.presets();
        let picked = usize::try_from(index).ok().and_then(|i| presets.get(i)).cloned();
        match (action, picked) {
            ("save", _) => self.preset_name_open(),
            ("apply", Some((name, keys))) => self.apply_preset(&name, &keys),
            ("delete", Some((name, _))) => {
                let text = tr!("Удалить набор «{0}»? Моды не изменятся.", name);
                self.confirm(tr!("Удалить набор"), &text, tr!("Удалить"), true, move |app| {
                    let rest: Vec<(String, Vec<String>)> = app.presets().into_iter().filter(|(n, _)| *n != name).collect();
                    app.save_presets(rest);
                });
            }
            _ => {}
        }
    }

    /// Сохраняет включённые сейчас моды как набор с этим названием (то же название — перезапись).
    pub(crate) fn preset_save(&mut self, name: &str) {
        let keys = maintenance::enabled_keys(&self.entries);
        let count = keys.len();
        let mut presets = self.presets();
        match presets.iter_mut().find(|(n, _)| n == name) {
            Some((_, old)) => *old = keys,
            None => presets.push((name.to_string(), keys)),
        }
        self.save_presets(presets);
        self.toast(&tr!("Набор «{0}» сохранён: {1} модов.", name, count), 1);
    }

    fn apply_preset(&mut self, name: &str, keys: &[String]) {
        let (enable, disable) = maintenance::preset_plan(&self.entries, keys);
        if enable.is_empty() && disable.is_empty() {
            self.toast(&tr!("Набор «{0}» уже применён.", name), 0);
            return;
        }
        let (enable, disable): (Vec<ModEntry>, Vec<ModEntry>) =
            (enable.into_iter().cloned().collect(), disable.into_iter().cloned().collect());
        if let Some(dir) = self.content_dir() {
            if crate::tools::game_running(dir.parent().unwrap_or(&dir)) {
                self.toast(tr!("Закройте игру: пока она запущена, Windows не даёт трогать файлы модов."), 2);
                return;
            }
        }
        let before = maintenance::enabled_keys(&self.entries);
        self.push_undo(&tr!("набор «{0}»", name), move |app| app.apply_preset(tr!("как было"), &before));
        let mut errors = self.rename_disabled(&disable, true);
        errors.extend(self.rename_disabled(&enable, false));
        self.store_results();
        self.refresh_rows();
        if errors.is_empty() {
            self.toast(&tr!("Набор «{0}»: включено {1}, выключено {2}.", name, enable.len(), disable.len()), 1);
        } else {
            self.toast(&errors.join("\n"), 3);
        }
    }

    // ------------------------------------------------------------------ Новое с прошлого раза

    /// Помечает обновления, которых не было при прошлом запуске программы, и запоминает нынешние (`last_seen`).
    pub(crate) fn mark_new_updates(&mut self) {
        let name = self.config.current_profile.clone();
        if !self.maint.seen_baseline.contains_key(&name) {
            let saved = self.config.extra.get("last_seen").and_then(|v| v.get(&name)).and_then(|v| serde_json::from_value(v.clone()).ok());
            self.maint.seen_baseline.insert(name.clone(), saved);
        }
        let baseline = self.maint.seen_baseline.get(&name).cloned().flatten();
        let current = mmu_core::view::mark_new_updates(&mut self.entries, baseline.as_ref());
        if baseline.is_none() {
            self.maint.seen_baseline.insert(name.clone(), Some(current.clone())); // Первый раз: точка отсчёта
        }
        let seen = self.config.extra.entry("last_seen").or_insert_with(|| serde_json::json!({}));
        if !seen.is_object() {
            *seen = serde_json::json!({});
        }
        seen[name.as_str()] = serde_json::to_value(current).unwrap_or_default();
        self.save_config();
    }

    // ------------------------------------------------------------------ Окно выбора

    pub(crate) fn show_choice(&mut self, choice: Choice) {
        let ui = ui_of(self);
        ui.set_cd_error(SharedString::new());
        ui.set_cd_busy(false);
        ui.set_cd_lines(ModelRc::default());
        match &choice {
            Choice::Migrate(m) => self.migrate_render(m),
            Choice::Speedup { items, checked } => self.speedup_render(items, checked),
            Choice::Clone { source, saves } => {
                let profile = self.config.profiles.get(source).cloned().unwrap_or_default();
                let target = clone_target(&profile.game_dir());
                ui.set_cd_caption(tr!("Клонировать сборку").into());
                ui.set_cd_title(source.as_str().into());
                ui.set_cd_text(tr!("Копия получит моды, настройки, шейдеры и ресурспаки — в ней можно пробовать новое, не трогая основную сборку.").into());
                ui.set_cd_name_label(tr!("Название копии").into());
                ui.set_cd_name(self.unique_profile_name(&tr!("{0} (копия)", source)).into());
                ui.set_cd_pick_label(SharedString::new());
                ui.set_cd_items(ModelRc::new(VecModel::from(vec![ChoiceItem {
                    text: tr!("Скопировать и миры").into(),
                    hint: tr!("Миры бывают большими — без них копия создаётся быстрее.").into(),
                    checked: *saves,
                }])));
                ui.set_cd_note(tr!("Папка копии: {0}", target.display()).into());
                ui.set_cd_ok_text(tr!("Клонировать").into());
            }
            Choice::Options { target, sources, checked } => {
                ui.set_cd_caption(tr!("Взять настройки игры").into());
                ui.set_cd_title(target.as_str().into());
                ui.set_cd_text(tr!("Выбранные разделы options.txt перепишутся настройками другой сборки, остальное останется как было. Перенос можно отменить.").into());
                ui.set_cd_name_label(SharedString::new());
                ui.set_cd_pick_label(tr!("Из сборки").into());
                let picks: Vec<SharedString> = sources.iter().map(|s| s.as_str().into()).collect();
                ui.set_cd_picks(ModelRc::new(VecModel::from(picks)));
                let index = ui.get_cd_pick_index().clamp(0, sources.len().saturating_sub(1) as i32);
                ui.set_cd_pick_index(index);
                let counts = sources
                    .get(index as usize)
                    .and_then(|s| self.config.profiles.get(s))
                    .map(|p| maintenance::options_available(&p.game_dir()))
                    .unwrap_or_default();
                let items: Vec<ChoiceItem> = OptionsCategory::ALL
                    .iter()
                    .zip(checked)
                    .map(|(c, on)| {
                        let n = counts.get(c).copied().unwrap_or(0);
                        ChoiceItem {
                            text: c.title().into(),
                            hint: if n == 0 { tr!("в этой сборке таких настроек нет").into() } else { tr!("настроек: {0}", n).into() },
                            checked: *on,
                        }
                    })
                    .collect();
                ui.set_cd_items(ModelRc::new(VecModel::from(items)));
                ui.set_cd_note(SharedString::new());
                ui.set_cd_ok_text(tr!("Перенести").into());
            }
        }
        self.maint.choice = Some(choice);
        ui.set_cd_visible(true);
    }

    fn unique_profile_name(&self, base: &str) -> String {
        let mut name = base.to_string();
        let mut n = 2;
        while self.config.profiles.contains_key(&name) {
            name = format!("{base} {n}");
            n += 1;
        }
        name
    }

    pub fn choice_toggled(&mut self, index: usize, value: bool) {
        match self.maint.choice.as_mut() {
            Some(Choice::Clone { saves, .. }) => *saves = value,
            Some(Choice::Options { checked, .. }) | Some(Choice::Speedup { checked, .. }) => {
                if let Some(c) = checked.get_mut(index) {
                    *c = value;
                }
            }
            Some(Choice::Migrate(m)) => m.disable = value,
            None => {}
        }
    }

    pub fn choice_picked(&mut self, index: usize) {
        if matches!(self.maint.choice, Some(Choice::Migrate(_))) {
            return self.migrate_picked(index);
        }
        if let Some(choice) = self.maint.choice.take() {
            self.show_choice(choice); // Счётчики настроек — для выбранной сборки
        }
    }

    pub(crate) fn choice_cancel(&mut self) {
        self.maint.choice = None;
        ui_of(self).set_cd_visible(false);
    }

    pub fn choice_ok(&mut self) {
        let ui = ui_of(self);
        match self.maint.choice.take() {
            Some(Choice::Migrate(m)) => self.migrate_go(m),
            Some(Choice::Speedup { items, checked }) => self.speedup_go(items, checked),
            Some(Choice::Clone { source, saves }) => {
                let name = ui.get_cd_name().trim().to_string();
                if name.is_empty() || self.config.profiles.contains_key(&name) {
                    ui.set_cd_error(tr!("Нужно новое название — такая сборка уже есть.").into());
                    self.maint.choice = Some(Choice::Clone { source, saves });
                    return;
                }
                let Some(profile) = self.config.profiles.get(&source).cloned() else { return self.choice_cancel() };
                let from = profile.game_dir();
                let target = clone_target(&from);
                ui.set_cd_busy(true);
                ui.set_cd_note(tr!("Копируем сборку…").into());
                self.maint.choice = Some(Choice::Clone { source: source.clone(), saves });
                std::thread::spawn(move || {
                    let result = maintenance::clone_game_dir(&from, &target, saves);
                    post(move |app| app.clone_done(source, name, target, result));
                });
            }
            Some(Choice::Options { target, sources, checked }) => {
                let index = ui.get_cd_pick_index().max(0) as usize;
                let categories: Vec<OptionsCategory> =
                    OptionsCategory::ALL.iter().zip(&checked).filter(|(_, on)| **on).map(|(c, _)| *c).collect();
                let (Some(source), Some(to)) =
                    (sources.get(index).and_then(|s| self.config.profiles.get(s)), self.config.profiles.get(&target))
                else {
                    return self.choice_cancel();
                };
                if categories.is_empty() {
                    ui.set_cd_error(tr!("Отметьте хотя бы один раздел.").into());
                    self.maint.choice = Some(Choice::Options { target, sources, checked });
                    return;
                }
                let (from_dir, to_dir) = (source.game_dir(), to.game_dir());
                match maintenance::transfer_options(&from_dir, &to_dir, &categories) {
                    Ok((changed, backup)) => {
                        self.choice_cancel();
                        let text = tr!("Настройки перенесены в «{0}»: изменено {1}. Подействуют при следующем запуске игры.", target, changed);
                        self.toast_with(&text, 1, tr!("Отменить"), 12, move |app| match maintenance::undo_options(&to_dir, backup.as_deref()) {
                            Ok(()) => app.toast(tr!("Настройки игры возвращены как были."), 1),
                            Err(e) => app.toast(&tr!("Не удалось вернуть настройки: {0}", e), 3),
                        });
                    }
                    Err(e) => {
                        ui.set_cd_error(format!("{e:#}").into());
                        self.maint.choice = Some(Choice::Options { target, sources, checked });
                    }
                }
            }
            None => self.choice_cancel(),
        }
    }

    fn clone_done(&mut self, source: String, name: String, target: PathBuf, result: anyhow::Result<Vec<String>>) {
        let ui = ui_of(self);
        let copied = match result {
            Ok(copied) => copied,
            Err(e) => {
                ui.set_cd_busy(false);
                ui.set_cd_note(SharedString::new());
                ui.set_cd_error(tr!("Не удалось клонировать: {0}", format!("{e:#}")).into());
                return;
            }
        };
        self.choice_cancel();
        let Some(mut profile) = self.config.profiles.get(&source).cloned() else { return };
        profile.mods_path = target.display().to_string();
        profile.source = "manual".into();
        profile.manual_mode = true;
        for key in ["bisect", "launches", "launch_check_skipped"] {
            profile.extra.remove(key);
        }
        self.config.profiles.insert(name.clone(), profile);
        self.save_config();
        self.refresh_profiles();
        let text = tr!("Сборка «{0}» создана: скопировано {1}.", name, copied.join(", "));
        let (left, right) = (source, name);
        self.toast_with(&text, 1, tr!("Сравнить"), 12, move |app| app.compare_profiles(&left, &right));
    }

    // ------------------------------------------------------------------ Сравнение сборок

    fn profile_mods(&self, name: &str) -> Vec<ModEntry> {
        if let Some(entries) = self.results.get(&(name.to_string(), Content::Mods)) {
            return entries.clone();
        }
        let Some(dir) = self.config.profiles.get(name).and_then(|p| Content::Mods.path(&p.game_dir(), None)) else { return Vec::new() };
        scan::index_content_with(&dir, Content::Mods, mmu_core::cache::ScanCache::open_default().as_mut(), &|_| {}).unwrap_or_default()
    }

    pub fn compare_profiles(&mut self, left: &str, right: &str) {
        let diff = maintenance::compare(&self.profile_mods(left), &self.profile_mods(right));
        let version = |e: &ModEntry| {
            let v = e.current_version();
            if v.is_empty() { e.file_name.clone() } else { v.to_string() }
        };
        let mut text = String::new();
        let mut section = |title: String, lines: Vec<String>| {
            if !lines.is_empty() {
                text.push_str(&format!("{title}\n{}\n\n", lines.join("\n")));
            }
        };
        section(tr!("Только в «{0}» ({1}):", left, diff.only_left.len()), diff.only_left.iter().map(|e| format!("  {}  {}", e.name, version(e))).collect());
        section(tr!("Только в «{0}» ({1}):", right, diff.only_right.len()), diff.only_right.iter().map(|e| format!("  {}  {}", e.name, version(e))).collect());
        section(
            tr!("Разные версии ({0}):", diff.different.len()),
            diff.different.iter().map(|(l, r)| format!("  {}  {} → {}", l.name, version(l), version(r))).collect(),
        );
        if text.is_empty() {
            text = tr!("Моды в сборках одинаковые.").to_string();
        }
        let summary = tr!("Одинаковых модов: {0}. Только слева: {1}, только справа: {2}, разные версии: {3}.", diff.same, diff.only_left.len(), diff.only_right.len(), diff.different.len());
        self.show_report(tr!("Сравнение сборок"), &format!("{left}  ↔  {right}"), &summary, text.trim_end());
    }

    // ------------------------------------------------------------------ Меню сборки

    pub fn clone_open(&mut self, name: &str) {
        let has_dir = self.config.profiles.get(name).is_some_and(|p| p.game_dir().is_dir());
        if !has_dir {
            self.toast(tr!("У сборки нет папки игры — клонировать нечего."), 2);
            return;
        }
        self.show_choice(Choice::Clone { source: name.to_string(), saves: false });
    }

    pub fn options_open(&mut self, target: &str) {
        let sources: Vec<String> = self
            .config
            .profiles
            .iter()
            .filter(|(n, p)| n.as_str() != target && p.game_dir().join(maintenance::OPTIONS_FILE).is_file())
            .map(|(n, _)| n.clone())
            .collect();
        if sources.is_empty() {
            self.toast(tr!("Ни в одной другой сборке ещё нет настроек игры — запустите её хотя бы раз."), 2);
            return;
        }
        // Сначала — открытая сборка, если настройки берут из неё
        let current = sources.iter().position(|s| *s == self.config.current_profile).unwrap_or(0);
        ui_of(self).set_cd_pick_index(current as i32);
        let checked = vec![true, true, true, false];
        self.show_choice(Choice::Options { target: target.to_string(), sources, checked });
    }
}
