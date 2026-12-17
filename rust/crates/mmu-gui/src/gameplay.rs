//! Игра: наблюдение за запуском, история запусков, разбор вылета, поиск проблемного мода и снимки сборки
//! (как `window/game.py` и снимки из `window/modpack.py` Python-версии).

use mmu_core::tr;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use mmu_core::bisect::BisectSession;
use mmu_core::stats::{self, Run};
use mmu_core::view::{format_size, Category};
use mmu_core::{crash, game, jar, ops, snapshots, transaction, Content, ModEntry};
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, with_app, App};
use crate::{CrashSuspect, HistoryItem};

/// Путь файла после выключения или включения (`.disabled` в конце имени).
fn toggled_path(path: &Path, disable: bool) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let base = jar::enabled_name(&name).to_string();
    path.with_file_name(if disable { format!("{base}.disabled") } else { base })
}

#[derive(Default)]
pub struct GameState {
    crash_files: Vec<PathBuf>,
    crash_entries: Vec<ModEntry>,
    crash_generation: u64,
    /// «Играть» нажата в этот момент (секунды Unix)
    launched_at: Option<f64>,
    started_at: Option<f64>,
    running: bool,
    timer: slint::Timer,
    snapshots: Vec<snapshots::Snapshot>,
}

impl App {
    pub(crate) fn game_is_running(&self) -> bool {
        self.game.running
    }

    pub(crate) fn mods_dir(&self) -> Option<PathBuf> {
        self.content_dir_for(Content::Mods)
    }

    // ------------------------------------------------------------------ Снимки

    pub fn refresh_snapshots(&mut self) {
        let Some(dir) = self.content_dir() else {
            self.game.snapshots.clear();
            ui_of(self).set_snapshots(ModelRc::default());
            return;
        };
        self.game.snapshots = snapshots::list(&dir);
        let items: Vec<HistoryItem> = self
            .game
            .snapshots
            .iter()
            .map(|s| {
                let mut subtitle = tr!("{0} файлов · {1}", s.files.len(), format_size(s.total_size));
                let reason = snapshots::reason_title(&s.reason);
                if !reason.is_empty() {
                    subtitle = format!("{reason} · {subtitle}");
                }
                HistoryItem {
                    title: tr!("Снимок — {0}", s.created.replace('T', " ")).into(),
                    subtitle: subtitle.into(),
                    details: SharedString::new(),
                }
            })
            .collect();
        ui_of(self).set_snapshots(ModelRc::new(VecModel::from(items)));
    }

    pub fn snapshot_action(&mut self, action: &str, index: i32) {
        let Some(dir) = self.content_dir() else { return };
        match action {
            "create" => match snapshots::create(&dir, "manual", self.content, "") {
                Ok(Some(s)) => self.toast(&tr!("Снимок сохранён: {0} файлов", s.files.len()), 1),
                Ok(None) => self.toast(tr!("Папка пуста — сохранять нечего"), 2),
                Err(e) => self.toast(&tr!("Не удалось сохранить снимок: {0}", format!("{:#}", e)), 3),
            },
            "restore" => {
                let Some(snapshot) = self.game.snapshots.get(index as usize).cloned() else { return };
                if game::game_running(&dir) || self.mods_dir().is_some_and(|m| game::game_running(&m)) {
                    self.toast(tr!("Закройте игру — пока она запущена, файлы модов заняты"), 3);
                    return;
                }
                let text = tr!("Папка вернётся к состоянию от {0} ({1} файлов). Нынешние файлы уйдут в бэкап — это можно откатить на вкладке «Операции».", snapshot.created.replace('T', " "), snapshot.files.len());
                let content = self.content;
                self.confirm(tr!("Вернуться к снимку?"), &text, tr!("Вернуться"), false, move |app| {
                    let errors = snapshots::restore(&dir, &snapshot, content);
                    if errors.is_empty() {
                        app.toast(tr!("Сборка возвращена к снимку"), 1);
                    } else {
                        app.toast(&tr!("Восстановлено с ошибками: {0}", errors.join("; ")), 3);
                    }
                    app.forget_results();
                    app.refresh_history();
                    app.open_profile();
                });
                return;
            }
            "delete" => {
                let Some(snapshot) = self.game.snapshots.get(index as usize).cloned() else { return };
                let text = tr!("Снимок от {0} будет удалён.", snapshot.created.replace('T', " "));
                self.confirm(tr!("Удалить снимок?"), &text, tr!("Удалить"), true, move |app| {
                    if let Err(e) = snapshots::delete(&snapshot) {
                        app.toast(&tr!("Не удалось удалить: {0}", e), 3);
                    }
                    app.refresh_snapshots();
                });
                return;
            }
            _ => {}
        }
        self.refresh_snapshots();
    }

    /// Перед обновлением нескольких модов — снимок папки (если не выключено в настройках).
    pub fn auto_snapshot(&mut self, reason: &str) {
        if !self.config.setting_bool("auto_snapshot", true) {
            return;
        }
        let Some(dir) = self.content_dir() else { return };
        match snapshots::create(&dir, reason, self.content, "") {
            Ok(Some(_)) => {
                let keep = self.config.setting_i64("snapshots_keep", 10).max(1) as usize;
                snapshots::prune(&dir, keep);
            }
            Ok(None) => {}
            Err(e) => self.log(&tr!("Снимок перед обновлением не сохранился: {0}", format!("{:#}", e))),
        }
    }

    // ------------------------------------------------------------------ Разбор вылета

    /// Окно разбора: отчёты сборки (новые первыми), preferred — какой открыть.
    pub fn crash_open(&mut self, preferred: Option<PathBuf>) {
        let profile = self.config.profile().clone();
        if profile.mods_path.is_empty() {
            return;
        }
        let files = crash::find_crash_files(&profile.game_dir());
        let mut entries: Vec<ModEntry> = self.mod_entries().into_iter().filter(|e| e.has_file()).collect();
        if entries.is_empty() {
            if let Some(dir) = self.mods_dir() {
                entries = mmu_core::scan::index_content_with(&dir, Content::Mods, mmu_core::cache::ScanCache::open_default().as_mut(), &|_| {})
                    .unwrap_or_default();
            }
        }
        let labels: Vec<SharedString> = files
            .iter()
            .map(|p| {
                let when = std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%d.%m.%Y %H:%M").to_string())
                    .unwrap_or_default();
                format!("{} — {when}", p.file_name().unwrap_or_default().to_string_lossy()).into()
            })
            .collect();
        let index = preferred.and_then(|p| files.iter().position(|f| *f == p)).unwrap_or(0);
        self.game.crash_files = files;
        self.game.crash_entries = entries;
        let ui = ui_of(self);
        ui.set_crash_files(ModelRc::new(VecModel::from(labels)));
        ui.set_crash_file_index(index as i32);
        ui.set_crash_summary(SharedString::new());
        ui.set_crash_fixes(ModelRc::default());
        ui.set_crash_suspects(ModelRc::default());
        ui.set_crash_visible(true);
        self.crash_analyze(index);
    }

    pub fn crash_analyze(&mut self, index: usize) {
        let Some(path) = self.game.crash_files.get(index).cloned() else { return };
        self.game.crash_generation += 1;
        let generation = self.game.crash_generation;
        let entries = self.game.crash_entries.clone();
        ui_of(self).set_crash_busy(true);
        std::thread::spawn(move || {
            let report = crash::analyze_file(&path, &entries);
            post(move |app| app.crash_analyzed(generation, report));
        });
    }

    fn crash_analyzed(&mut self, generation: u64, report: std::io::Result<crash::CrashReport>) {
        if generation != self.game.crash_generation {
            return;
        }
        let ui = ui_of(self);
        ui.set_crash_busy(false);
        let report = match report {
            Ok(r) => r,
            Err(e) => {
                ui.set_crash_summary(tr!("Файл не читается: {0}", e).into());
                return;
            }
        };
        ui.set_crash_summary(report.summary.join("\n").into());
        ui.set_crash_fixes(ModelRc::new(VecModel::from(self.crash_fixes(&report))));
        ui.set_crash_loader_problem(report.diagnosis.iter().any(|d| d.kind == "loader"));
        let suspects: Vec<CrashSuspect> = report
            .suspects
            .iter()
            .filter_map(|s| {
                let e = self.game.crash_entries.get(s.index)?;
                Some(CrashSuspect {
                    key: e.file_name.as_str().into(),
                    name: e.name.as_str().into(),
                    reasons: format!("{} · {}", s.reasons.join(", "), e.file_name).into(),
                    disabled: e.disabled,
                })
            })
            .collect();
        ui.set_crash_suspects(ModelRc::new(VecModel::from(suspects)));
    }

    pub fn crash_suspect(&mut self, key: &str, action: &str) {
        let Some(entry) = self.game.crash_entries.iter().find(|e| e.file_name == key).cloned() else { return };
        match action {
            "show" => {
                ui_of(self).set_crash_visible(false);
                self.show_entry(jar::enabled_name(&entry.file_name));
            }
            "disable" => {
                let disable = !entry.disabled;
                let new_path = if self.content == Content::Mods {
                    let errors = self.rename_disabled(std::slice::from_ref(&entry), disable);
                    self.store_results();
                    self.refresh_rows();
                    if !errors.is_empty() {
                        self.toast(&errors.join("\n"), 3);
                        return;
                    }
                    toggled_path(&entry.path, disable)
                } else {
                    match ops::set_disabled(&entry.path, disable) {
                        Ok(p) => p,
                        Err(e) => {
                            self.toast(&tr!("{0}: {1} — закройте игру", entry.name, format!("{:#}", e)), 3);
                            return;
                        }
                    }
                };
                if let Some(e) = self.game.crash_entries.iter_mut().find(|e| e.file_name == key) {
                    e.disabled = disable;
                    e.file_name = new_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    e.path = new_path;
                }
                self.toast(&format!("«{}» {}", entry.name, if disable { tr!("выключен") } else { tr!("включен") }), 1);
                let index = ui_of(self).get_crash_file_index().max(0) as usize;
                self.crash_analyze(index);
            }
            _ => {}
        }
    }

    pub fn crash_open_file(&mut self) {
        let index = ui_of(self).get_crash_file_index().max(0) as usize;
        if let Some(path) = self.game.crash_files.get(index) {
            ops::open(&path.display().to_string());
        }
    }

    /// Показать мод в списке «Моды» (сброс фильтров, выбор строки).
    fn show_entry(&mut self, enabled_file: &str) {
        let ui = ui_of(self);
        ui.set_page(0);
        if self.content != Content::Mods {
            self.set_content(0);
        }
        self.query.clear();
        ui.set_query(SharedString::new());
        self.tag = None;
        self.category = Category::All;
        let key = self.entries.iter().find(|e| jar::enabled_name(&e.file_name) == enabled_file).map(|e| e.row_key());
        match key {
            Some(key) => {
                self.selected = Some(key);
                self.refresh_rows();
            }
            None => self.refresh_rows(),
        }
    }

    // ------------------------------------------------------------------ Поиск проблемного мода

    pub fn bisect_session(&self) -> Option<BisectSession> {
        serde_json::from_value(self.config.profile().extra.get("bisect")?.clone()).ok()
    }

    fn save_bisect(&mut self, session: Option<&BisectSession>) {
        match session {
            Some(s) => {
                self.config.profile_mut().extra.insert("bisect".into(), serde_json::to_value(s).unwrap_or_default());
            }
            None => {
                self.config.profile_mut().extra.remove("bisect");
            }
        }
        self.save_config();
    }

    pub fn bisect_start(&mut self) {
        ui_of(self).set_crash_visible(false);
        if self.busy || self.bisect_session().is_some() {
            return;
        }
        if self.content != Content::Mods {
            self.set_content(0);
        }
        let mods: Vec<ModEntry> = self.entries.iter().filter(|e| e.has_file()).cloned().collect();
        let name = |e: &ModEntry| jar::enabled_name(&e.file_name).to_string();
        let enabled: Vec<String> = mods.iter().filter(|e| !e.disabled).map(name).collect();
        if enabled.len() < 2 {
            self.toast(tr!("Для поиска нужно хотя бы два включённых мода"), 2);
            return;
        }
        if self.mods_dir().is_some_and(|d| game::game_running(&d)) {
            self.toast(tr!("Закройте игру — пока она запущена, моды нельзя выключать"), 3);
            return;
        }
        let by_pid: HashMap<&str, String> = mods.iter().filter_map(|e| Some((e.project_id.as_deref()?, name(e)))).collect();
        let mut requires: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for e in &mods {
            for (pid, kind) in &e.deps {
                if let Some(dep) = by_pid.get(pid.as_str()).filter(|_| kind == "required") {
                    requires.entry(name(e)).or_default().insert(dep.clone());
                }
            }
        }
        let disabled: Vec<String> = mods.iter().filter(|e| e.disabled).map(name).collect();
        let session = BisectSession::start(&enabled, &disabled, requires);
        let steps = session.steps_left().max(1);
        let text = tr!("Программа будет по очереди выключать половину модов, а вы — запускать игру и отвечать, осталась ли проблема. \
             Понадобится около {0} запусков игры.\n\nМоды, которые нужны выключенным, выключаются вместе с ними — ложных \
             ошибок из-за зависимостей не будет. В конце всё вернётся как было.", steps);
        self.confirm(tr!("Поиск проблемного мода"), &text, tr!("Начать"), false, move |app| {
            if !app.auto_bisect_available() {
                app.save_bisect(Some(&session));
                app.apply_bisect_state(&session);
                return;
            }
            let text = tr!("Автоматически — программа сама запускает игру через {0}, ждёт главного меню или вылета, закрывает игру и делает следующий шаг. Подходит, если игра вылетает при запуске.\n\nВручную — игру запускаете вы и отвечаете кнопками. Подходит для любой проблемы, в том числе в мире.", app.config.profile().source_title());
            let manual = session.clone();
            app.confirm3(
                tr!("Как проверять запуск?"),
                &text,
                tr!("Автоматически"),
                tr!("Вручную"),
                move |app| {
                    app.save_bisect(Some(&session));
                    app.apply_bisect_state(&session);
                    app.start_auto_step();
                },
                move |app| {
                    app.save_bisect(Some(&manual));
                    app.apply_bisect_state(&manual);
                },
            );
        });
    }

    /// Приводит папку к состоянию: выключены ровно эти моды (по имени файла без .disabled).
    fn set_disabled_names(&mut self, names: &HashSet<String>) {
        let mods: Vec<ModEntry> = self.entries.iter().filter(|e| e.has_file()).cloned().collect();
        let off = |e: &ModEntry| names.contains(jar::enabled_name(&e.file_name));
        let to_disable: Vec<ModEntry> = mods.iter().filter(|e| !e.disabled && off(e)).cloned().collect();
        let to_enable: Vec<ModEntry> = mods.iter().filter(|e| e.disabled && !off(e)).cloned().collect();
        let mut errors = self.rename_disabled(&to_disable, true);
        errors.extend(self.rename_disabled(&to_enable, false));
        self.store_results();
        self.refresh_rows();
        if !errors.is_empty() {
            self.toast(&tr!("Не всё переключилось — закройте игру и повторите.\n{0}", errors.join("\n")), 3);
        }
    }

    fn apply_bisect_state(&mut self, session: &BisectSession) {
        if self.content != Content::Mods {
            self.set_content(0);
        }
        let mut names: HashSet<String> = session.original_disabled.iter().cloned().collect();
        if !session.done() {
            names.extend(session.disabled_now.iter().cloned());
        }
        self.set_disabled_names(&names);
        if let Some(culprit) = session.culprit() {
            self.show_entry(culprit);
        }
        self.refresh_bisect_banner();
    }

    /// Баннер над списком: шаг поиска или найденный мод.
    pub fn refresh_bisect_banner(&self) {
        let ui = ui_of(self);
        let session = self.bisect_session().filter(|_| self.content == Content::Mods);
        let auto = self.auto_bisect_status().filter(|_| session.is_some());
        let (text, done) = match &session {
            None => (String::new(), false),
            Some(s) if auto.is_some() && !s.done() => (
                tr!("Автоматический поиск — шаг {0} из ~{1}. Выключено модов: {2}, подозреваемых: {3}.\nСейчас: {4} Ничего нажимать не нужно.", s.step + 1, s.step + s.steps_left(), s.disabled_now.len(), s.suspects.len(), auto.unwrap_or("")),
                false,
            ),
            Some(s) if s.done() => {
                let culprit = s.culprit().unwrap_or("");
                let name = self.entries.iter().find(|e| jar::enabled_name(&e.file_name) == culprit).map(|e| e.name.clone()).unwrap_or(culprit.to_string());
                (tr!("Проблемный мод найден: «{0}». Выключить его, а остальное вернуть как было?", name), true)
            }
            Some(s) => (
                tr!("Поиск проблемного мода: шаг {0} из {1}. Выключено модов: {2}, подозреваемых: {3}. Запустите игру и проверьте, осталась ли проблема.", s.step + 1, s.step + s.steps_left(), s.disabled_now.len(), s.suspects.len()),
                false,
            ),
        };
        ui.set_bisect_text(text.into());
        ui.set_bisect_done(done);
        ui.set_bisect_auto_running(auto.is_some() && !done);
        ui.set_bisect_auto_available(self.auto_bisect_available());
    }

    pub fn bisect_action(&mut self, action: &str) {
        let Some(session) = self.bisect_session() else {
            self.refresh_bisect_banner();
            return;
        };
        match action {
            "yes" | "no" => {
                if self.mods_dir().is_some_and(|d| game::game_running(&d)) {
                    self.toast(tr!("Сначала закройте игру"), 2);
                    return;
                }
                self.bisect_answer(action == "yes");
            }
            "auto" => {
                if self.mods_dir().is_some_and(|d| game::game_running(&d)) {
                    self.toast(tr!("Сначала закройте игру"), 2);
                    return;
                }
                self.start_auto_step();
            }
            "stop-auto" => self.stop_auto_bisect(true),
            "keep" | "restore" => self.bisect_finish(&session, action == "keep"),
            "cancel" => {
                self.confirm_or(
                    tr!("Прервать поиск"),
                    tr!("Вернуть все моды в состояние до начала поиска?"),
                    tr!("Вернуть"),
                    move |app| app.bisect_finish(&session, false),
                    |_| {},
                );
            }
            _ => {}
        }
    }

    /// Ответ на шаг поиска: осталась ли проблема.
    pub(crate) fn bisect_answer(&mut self, problem_persists: bool) {
        let Some(mut session) = self.bisect_session() else { return };
        session.answer(problem_persists);
        self.save_bisect(Some(&session));
        self.apply_bisect_state(&session);
    }

    fn bisect_finish(&mut self, session: &BisectSession, keep_culprit_disabled: bool) {
        self.stop_auto_bisect(false);
        self.save_bisect(None);
        let mut names: HashSet<String> = session.original_disabled.iter().cloned().collect();
        let culprit = session.culprit().map(str::to_string);
        if keep_culprit_disabled {
            names.extend(culprit.clone());
        }
        self.set_disabled_names(&names);
        self.refresh_bisect_banner();
        let text = match culprit.filter(|_| keep_culprit_disabled) {
            Some(c) => tr!("Поиск завершён: «{0}» выключен, остальное вернулось как было", c),
            None => tr!("Поиск завершён: все моды вернулись как были").to_string(),
        };
        self.toast(&text, 1);
    }

    // ------------------------------------------------------------------ Наблюдение за игрой

    pub fn game_watch_start(&mut self) {
        self.game.timer.start(slint::TimerMode::Repeated, Duration::from_secs(4), || {
            with_app(|a| a.poll_game());
        });
    }

    /// «Играть» нажата: ждём, что игра займёт файлы модов или упадёт ещё до этого.
    pub fn game_launched(&mut self) {
        self.game.launched_at = Some(game::now());
    }

    fn poll_game(&mut self) {
        let Some(mods) = self.mods_dir().filter(|d| d.is_dir()) else { return };
        if self.busy {
            return;
        }
        let running = game::game_running(&mods);
        if self.auto_bisect_running() {
            self.auto_bisect_poll(running);
            return;
        }
        let game_dir = self.config.profile().game_dir();
        if running && !self.game.running {
            self.game.running = true;
            self.game.started_at = Some(self.game.launched_at.unwrap_or_else(game::now));
        } else if !running && self.game.running {
            self.game.running = false;
            let started = self.game.started_at.take();
            self.after_game_exit(started, None);
        } else if let Some(launched) = self.game.launched_at.filter(|t| !running && game::now() - t < 300.0) {
            // Игра могла упасть ещё до того, как заняла файлы модов (ошибка загрузчика)
            let state = game::run_state(&game_dir, launched);
            if state.crashed {
                self.after_game_exit(Some(launched), Some(state));
            }
        }
    }

    fn after_game_exit(&mut self, started: Option<f64>, state: Option<game::RunState>) {
        self.game.launched_at = None;
        let game_dir = self.config.profile().game_dir();
        let since = started.unwrap_or_else(|| game::now() - 3600.0);
        let state = state.unwrap_or_else(|| game::run_state(&game_dir, since));
        // Запуски при поиске проблемного мода — не в счёт
        if started.is_some() && self.bisect_session().is_none() {
            let run = Run { start: since, menu: state.reached_menu, crashed: state.crashed, load: game::load_seconds(&game_dir, since) };
            let history = game::record(self.config.profile().extra.get("launches"), &run);
            self.config.profile_mut().extra.insert("launches".into(), history);
            self.save_config();
            if let Some(load) = run.load {
                self.log(&tr!("Игра загрузилась за {0} с", load));
            }
        }
        if !state.crashed {
            return;
        }
        self.log(&tr!("Игра завершилась с ошибкой: {0}", state.reason));
        let file = state.crash_file.clone();
        if self.bisect_session().is_some() {
            self.toast(tr!("Игра вылетела — ответьте «Проблема осталась» в поиске проблемного мода"), 2);
            return;
        }
        if self.config.setting_bool("auto_crash_analysis", true) {
            self.toast(tr!("Игра вылетела — открываю разбор"), 2);
            self.crash_open(file);
        } else {
            self.toast_with(tr!("Игра вылетела"), 2, tr!("Разобрать"), 15, move |app| app.crash_open(file));
        }
        self.suggest_rollback_after_crash();
    }

    /// До операции с модами игра запускалась, после — вылетает: предлагаем откатить именно её.
    fn suggest_rollback_after_crash(&mut self) {
        let Some(mods) = self.mods_dir() else { return };
        let runs = stats::runs_from(self.config.profile().extra.get("launches"));
        let operations = transaction::list(&mods);
        let Some(stored) = game::suspect_operation(&runs, &operations).cloned() else { return };
        let when = stored.manifest.created.replace('T', " ");
        let text = tr!("До изменения модов {0} игра запускалась, а после — вылетает ({1}). Откатить это изменение?", when.get(..16).unwrap_or(&when), game::changed_mods(&stored, 4));
        self.toast_with(&text, 2, tr!("Откатить"), 30, move |app| app.confirm_rollback(mods, stored));
    }
}
