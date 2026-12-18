//! Обслуживание поставленной сборки: «Обновить сборку…» (что изменится, затем обновление с отменой)
//! и «Проверить сборку…» (сверка файлов, докачка испорченного). Сама работа — карточкой в очереди сборок.

use mmu_core::tr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use mmu_core::config;
use mmu_core::modpack::{self, FileErrors, PackPlan};
use mmu_core::modpack_maint::{self as maint, RepairPlan, UpdatePlan};
use mmu_core::modrinth::Client;
use slint::SharedString;

use crate::app::{post, ui_of, App};
use crate::modpacks::{loader_name, Retry};

const LIST_LIMIT: usize = 40;

pub(crate) struct Task {
    generation: u64,
    profile: String,
    game_dir: PathBuf,
    cancel: std::sync::Arc<AtomicBool>,
    ready: Option<Ready>,
}

enum Ready {
    Update(PackPlan, UpdatePlan),
    Repair(PackPlan, RepairPlan),
}

fn packs_folder() -> PathBuf {
    config::data_dir().join("modpacks")
}

fn versions_text(game: Option<&str>, loader: Option<&str>, loader_version: Option<&str>) -> String {
    format!("Minecraft {} · {} {}", game.unwrap_or("?"), loader_name(loader), loader_version.unwrap_or("")).trim().to_string()
}

/// Список с ограничением длины: «• a», «• b», «…и ещё 12».
fn bullets(out: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("{title} ({}):\n", items.len()));
    for item in items.iter().take(LIST_LIMIT) {
        out.push_str(&format!("  • {item}\n"));
    }
    if items.len() > LIST_LIMIT {
        out.push_str(&tr!("  …и ещё {0}\n", items.len() - LIST_LIMIT));
    }
    out.push('\n');
}

impl App {
    fn task_open(&mut self, name: &str, caption: &str, info: &str) -> Option<(u64, PathBuf, serde_json::Value, std::sync::Arc<AtomicBool>)> {
        let game_dir = self.config.profiles.get(name)?.game_dir();
        let Some(state) = modpack::load_state(&game_dir) else {
            self.toast(tr!("Это не сборка из каталога — обновлять и проверять нечего."), 2);
            return None;
        };
        self.modpacks.generation += 1;
        let generation = self.modpacks.generation;
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        self.modpacks.task = Some(Task { generation, profile: name.into(), game_dir: game_dir.clone(), cancel: cancel.clone(), ready: None });
        let ui = ui_of(self);
        ui.set_pt_caption(caption.into());
        ui.set_pt_title(state["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(name).into());
        ui.set_pt_info(info.into());
        ui.set_pt_details(SharedString::new());
        ui.set_pt_progress(-1.0);
        ui.set_pt_busy(true);
        ui.set_pt_action(SharedString::new());
        ui.set_pt_visible(true);
        Some((generation, game_dir, state, cancel))
    }

    fn task_current(&mut self, generation: u64) -> Option<&mut Task> {
        self.modpacks.task.as_mut().filter(|t| t.generation == generation)
    }

    pub fn task_cancel(&mut self) {
        if let Some(task) = self.modpacks.task.take() {
            task.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.modpacks.generation += 1;
        ui_of(self).set_pt_visible(false);
    }

    fn task_failed(&mut self, generation: u64, error: anyhow::Error) {
        if self.task_current(generation).is_none() {
            return;
        }
        let ui = ui_of(self);
        ui.set_pt_busy(false);
        ui.set_pt_progress(-1.0);
        ui.set_pt_info(tr!("Не получилось: {0}", format!("{:#}", error)).into());
    }

    // --- Обновление ---

    /// «Обновить сборку…»: ищем новую версию, качаем её и показываем, что изменится.
    pub fn modpack_update_open(&mut self, name: &str) {
        let Some((generation, game_dir, state, cancel)) = self.task_open(name, tr!("Обновление сборки"), tr!("Ищем новую версию…")) else { return };
        std::thread::spawn(move || {
            let client = Client::default();
            let result = (|| {
                let Some(release) = maint::check_update(client.agent(), &state)? else { return Ok(None) };
                let mut plan = modpack::load_plan(&modpack::download_pack(client.agent(), &release, &packs_folder(), &cancel)?)?;
                plan.source = Some(release);
                if !plan.manual().is_empty() {
                    mmu_core::modpack_manual::resolve_manual(&client, &mut plan);
                }
                let update = maint::plan_update(&state, &plan, &game_dir)?;
                Ok::<_, anyhow::Error>(Some((plan, update)))
            })();
            post(move |app| app.modpack_update_ready(generation, state, result));
        });
    }

    fn modpack_update_ready(&mut self, generation: u64, state: serde_json::Value, result: anyhow::Result<Option<(PackPlan, UpdatePlan)>>) {
        let (plan, update) = match result {
            Ok(Some(found)) => found,
            Ok(None) => {
                if self.task_current(generation).is_some() {
                    let ui = ui_of(self);
                    ui.set_pt_busy(false);
                    ui.set_pt_info(tr!("Установлена последняя версия: {0}.", state["version"].as_str().unwrap_or("?")).into());
                }
                return;
            }
            Err(e) => return self.task_failed(generation, e),
        };
        let Some(task) = self.task_current(generation) else { return };
        let before = versions_text(state["game_version"].as_str(), state["loader"].as_str(), state["loader_version"].as_str());
        let after = versions_text(plan.game_version.as_deref(), plan.loader.as_deref(), plan.loader_version.as_deref());
        let mut info = format!("{} → {}.", state["version"].as_str().unwrap_or("?"), plan.version);
        if before != after {
            info.push_str(&tr!(" Версии меняются: {0} → {1}.", before, after));
        }
        let summary = maint::describe_update(&update);
        let mut details = String::new();
        let updated: Vec<String> = summary.updated.iter().map(|(a, b)| format!("{a} → {b}")).collect();
        bullets(&mut details, tr!("Обновится"), &updated);
        bullets(&mut details, tr!("Добавится"), &summary.added);
        bullets(&mut details, tr!("Уйдёт из сборки"), &summary.removed);
        if !update.overrides.is_empty() {
            details.push_str(&tr!("Настроек сборки обновится: {0}\n\n", update.overrides.len()));
        }
        bullets(&mut details, tr!("Ваши моды останутся"), &update.user_mods);
        bullets(&mut details, tr!("Настройки, которые вы меняли, не трогаем"), &update.kept);
        if update.is_empty() {
            info.push_str(tr!(" Файлы уже как в новой версии — запомним её номер."));
        } else {
            info.push_str(tr!(" Всё заменённое уйдёт в бэкап — обновление можно отменить."));
        }
        let version = plan.version.clone();
        task.ready = Some(Ready::Update(plan, update));
        let ui = ui_of(self);
        ui.set_pt_busy(false);
        ui.set_pt_info(info.into());
        ui.set_pt_details(details.trim_end().into());
        ui.set_pt_action(tr!("Обновить до {0}", version).into());
    }

    fn modpack_update_start(&mut self, profile: String, game_dir: PathBuf, plan: PackPlan, update: UpdatePlan) {
        let title = tr!("Обновление «{0}»", profile);
        let (id, cancel) = self.new_job(title, Some(profile.clone()));
        self.log(&tr!("Обновление сборки «{0}» до {1}", profile, plan.version));
        self.queue_work(id, Box::new(move || {
            let client = Client::default();
            let progress = move |done: usize, total: usize, text: &str| {
                let text = text.to_string();
                post(move |app| app.job_progress(id, done, total, text));
            };
            let result = maint::apply_update(client.agent(), &update, &plan, &game_dir, &progress, &cancel);
            post(move |app| app.modpack_updated(id, profile, game_dir, plan, result));
        }));
    }

    fn modpack_updated(&mut self, id: i32, profile: String, game_dir: PathBuf, plan: PackPlan, result: anyhow::Result<PathBuf>) {
        let cancelled = self.job(id).map(|j| j.cancel.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(false);
        let backup = match result {
            Ok(backup) => backup,
            Err(e) => {
                if let Some(job) = self.job(id) {
                    job.state = 3;
                    job.text = if cancelled { tr!("Отменено — сборка осталась прежней").into() } else { tr!("Не обновлена: {0}", format!("{:#}", e)) };
                }
                self.refresh_jobs();
                if !cancelled {
                    self.toast(&tr!("Сборка «{0}» не обновлена, всё осталось как было: {1}", profile, format!("{:#}", e)), 3);
                }
                return;
            }
        };
        let old = self.set_profile_versions(&profile, plan.game_version.clone(), plan.loader_version.clone());
        if let Some(job) = self.job(id) {
            job.state = 2;
            job.text = tr!("Обновлена до {0}", plan.version);
        }
        self.refresh_jobs();
        self.after_pack_change(&game_dir);
        let manual: Vec<_> = mmu_core::modpack_manual::still_missing(&plan.files, &game_dir).into_iter().cloned().collect();
        if !manual.is_empty() {
            let (title, dir, subs) = (profile.clone(), game_dir.clone(), plan.substitutes.clone());
            self.open_manual_files(&title, manual, dir, subs, |_, _| {});
        }
        self.toast_with(&tr!("Сборка «{0}» обновлена до {1}.", profile, plan.version), 1, tr!("Отменить"), 20, move |app| {
            app.modpack_update_undo(id, profile, game_dir, backup, old);
        });
    }

    fn modpack_update_undo(&mut self, id: i32, profile: String, game_dir: PathBuf, backup: PathBuf, old: (String, String)) {
        match maint::undo_update(&backup, &game_dir) {
            Ok(()) => {
                if let Some(job) = self.job(id) {
                    job.text = tr!("Обновление отменено — сборка прежней версии").into();
                }
                self.refresh_jobs();
                self.set_profile_versions(&profile, Some(old.0), Some(old.1));
                self.after_pack_change(&game_dir);
                self.toast(tr!("Сборка возвращена к прежней версии."), 1);
            }
            Err(e) => self.toast(&tr!("Не удалось вернуть сборку: {0}", format!("{:#}", e)), 3),
        }
    }

    /// Версии игры и загрузчика у сборки программы после обновления; возвращает прежние.
    fn set_profile_versions(&mut self, profile: &str, game: Option<String>, loader: Option<String>) -> (String, String) {
        let Some(p) = self.config.profiles.get_mut(profile) else { return Default::default() };
        let old = (p.game_version.clone(), p.loader_version.clone());
        if let Some(game) = game.filter(|g| !g.is_empty()) {
            p.game_version = game;
        }
        if let Some(loader) = loader.filter(|l| !l.is_empty()) {
            p.loader_version = loader;
        }
        self.save_config();
        old
    }

    /// Сборка изменилась целиком: забываем прошлые проверки и перечитываем, если она открыта.
    fn after_pack_change(&mut self, game_dir: &Path) {
        self.forget_results();
        if self.config.profile().game_dir() == game_dir && !self.busy {
            self.open_profile();
        } else {
            self.refresh_profiles();
        }
    }

    /// При открытии сборки из каталога: не вышла ли её новая версия (раз за запуск программы).
    pub(crate) fn modpack_auto_check(&mut self) {
        let name = self.config.current_profile.clone();
        let game_dir = self.config.profile().game_dir();
        if self.config.profile().mods_path.is_empty() || self.modpacks.update_checked.contains(&name) {
            return;
        }
        let Some(state) = modpack::load_state(&game_dir) else { return };
        self.modpacks.update_checked.insert(name.clone());
        std::thread::spawn(move || {
            let Ok(Some(release)) = maint::check_update(Client::default().agent(), &state) else { return };
            let title = state["title"].as_str().unwrap_or("").to_string();
            post(move |app| {
                if app.config.current_profile != name {
                    return;
                }
                let title = if title.is_empty() { name.clone() } else { title };
                app.toast_with(&tr!("Вышла новая версия сборки «{0}»: {1}", title, release.version), 1, tr!("Обновить"), 15, move |app| {
                    app.modpack_update_open(&name);
                });
            });
        });
    }

    // --- Проверка ---

    /// «Проверить сборку…»: сверка файлов с поставленным выпуском.
    pub fn modpack_repair_open(&mut self, name: &str) {
        let Some((generation, game_dir, state, cancel)) = self.task_open(name, tr!("Проверка сборки"), tr!("Готовим список файлов сборки…")) else { return };
        std::thread::spawn(move || {
            let client = Client::default();
            let result = (|| {
                let mut plan = maint::installed_plan(client.agent(), &state, &packs_folder(), &cancel)?;
                if !plan.manual().is_empty() {
                    mmu_core::modpack_manual::resolve_manual(&client, &mut plan);
                }
                let progress = move |done: usize, total: usize, text: &str| {
                    let text = text.to_string();
                    post(move |app| app.task_progress(generation, done, total, text));
                };
                let repair = maint::plan_repair(&plan, &game_dir, &progress, &cancel)?;
                Ok::<_, anyhow::Error>((plan, repair))
            })();
            post(move |app| app.modpack_repair_ready(generation, result));
        });
    }

    fn task_progress(&mut self, generation: u64, done: usize, total: usize, text: String) {
        if self.task_current(generation).is_none() {
            return;
        }
        let ui = ui_of(self);
        ui.set_pt_progress(if total > 0 { done as f32 / total as f32 } else { 0.0 });
        ui.set_pt_info(if total > 0 { tr!("{0} из {1}: {2}", done, total, text) } else { text }.into());
    }

    fn modpack_repair_ready(&mut self, generation: u64, result: anyhow::Result<(PackPlan, RepairPlan)>) {
        let (plan, repair) = match result {
            Ok(found) => found,
            Err(e) => return self.task_failed(generation, e),
        };
        let ui = ui_of(self);
        let Some(task) = self.task_current(generation) else { return };
        ui.set_pt_busy(false);
        ui.set_pt_progress(-1.0);
        if repair.is_empty() {
            ui.set_pt_info(tr!("Всё в порядке: файлов проверено — {0}, все на месте и целые.", repair.checked).into());
            return;
        }
        let mut info = vec![tr!("Проверено файлов: {0}.", repair.checked)];
        if !repair.missing.is_empty() {
            info.push(tr!("Не хватает: {0}.", repair.missing.len()));
        }
        if !repair.broken.is_empty() {
            info.push(tr!("Испорчены (не совпала контрольная сумма): {0}.", repair.broken.len()));
        }
        if !repair.overrides.is_empty() {
            info.push(tr!("Пропали настройки из сборки: {0}.", repair.overrides.len()));
        }
        if !repair.prism_cfg.is_empty() {
            info.push(tr!("В instance.cfg не хватает полей: {0} — Prism может не показать сборку.", repair.prism_cfg.len()));
        }
        let mut details = String::new();
        bullets(&mut details, tr!("Не хватает"), &repair.missing.iter().map(|f| f.path.clone()).collect::<Vec<_>>());
        bullets(&mut details, tr!("Испорчены"), &repair.broken.iter().map(|f| f.path.clone()).collect::<Vec<_>>());
        bullets(&mut details, tr!("Настройки сборки"), &repair.overrides);
        bullets(&mut details, tr!("Только с сайта автора — скачайте вручную"), &repair.manual.iter().map(|f| f.path.clone()).collect::<Vec<_>>());
        let fixable = !repair.download().is_empty() || !repair.overrides.is_empty() || !repair.prism_cfg.is_empty() || !repair.manual.is_empty();
        task.ready = Some(Ready::Repair(plan, repair));
        ui.set_pt_info(info.join(" ").into());
        ui.set_pt_details(details.trim_end().into());
        ui.set_pt_action(if fixable { tr!("Исправить").into() } else { SharedString::new() });
    }

    fn modpack_repair_start(&mut self, profile: String, game_dir: PathBuf, plan: PackPlan, repair: RepairPlan) {
        let (id, cancel) = self.new_job(tr!("Проверка «{0}»", profile), Some(profile.clone()));
        self.queue_work(id, Box::new(move || {
            let client = Client::default();
            let progress = move |done: usize, total: usize, text: &str| {
                let text = text.to_string();
                post(move |app| app.job_progress(id, done, total, text));
            };
            let result = maint::apply_repair(client.agent(), &repair, &plan, &game_dir, &progress, &cancel);
            let counts = (repair.download().len(), repair.overrides.len());
            post(move |app| app.modpack_repaired(id, profile, game_dir, plan, counts, result));
        }));
    }

    fn modpack_repaired(&mut self, id: i32, profile: String, game_dir: PathBuf, plan: PackPlan, counts: (usize, usize), result: anyhow::Result<FileErrors>) {
        let cancelled = self.job(id).map(|j| j.cancel.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(false);
        let ready = tr!("Сборка исправлена").to_string();
        match result {
            Ok(errors) if errors.is_empty() => {
                if let Some(job) = self.job(id) {
                    job.state = 2;
                    job.text = tr!("Исправлена: перекачано файлов — {0}, возвращено настроек — {1}", counts.0, counts.1);
                }
                self.toast(&tr!("Сборка «{0}» исправлена.", profile), 1);
                self.after_pack_change(&game_dir);
                let manual: Vec<_> = mmu_core::modpack_manual::still_missing(&plan.files, &game_dir).into_iter().cloned().collect();
                if !manual.is_empty() {
                    let subs = plan.substitutes.clone();
                    self.open_manual_files(&profile, manual, game_dir, subs, |app, _| app.refresh_jobs());
                }
            }
            Ok(errors) => {
                for (path, error) in &errors {
                    self.log(&tr!("Сборка «{0}»: не скачался {1}: {2}", profile, path, error));
                }
                let failed: Vec<String> = errors.into_iter().map(|(p, _)| p).collect();
                if let Some(job) = self.job(id) {
                    job.state = 4;
                    job.text = tr!("Не скачалось файлов: {0}", failed.len());
                    job.retry = Some(Retry { plan, game_dir, failed, ready });
                }
            }
            Err(e) => {
                if let Some(job) = self.job(id) {
                    job.state = 3;
                    job.text = if cancelled { tr!("Отменено").into() } else { tr!("Ошибка: {0}", format!("{:#}", e)) };
                }
            }
        }
        self.refresh_jobs();
    }

    /// Главная кнопка окна: «Обновить до …» или «Исправить».
    pub fn task_act(&mut self) {
        let Some(task) = self.modpacks.task.take() else { return };
        ui_of(self).set_pt_visible(false);
        match task.ready {
            Some(Ready::Update(plan, update)) => self.modpack_update_start(task.profile, task.game_dir, plan, update),
            Some(Ready::Repair(plan, repair)) => self.modpack_repair_start(task.profile, task.game_dir, plan, repair),
            None => {}
        }
    }
}

pub fn connect(ui: &crate::AppWindow) {
    ui.on_pt_act(|| { crate::app::with_app(|a| a.task_act()); });
    ui.on_pt_cancel(|| { crate::app::with_app(|a| a.task_cancel()); });
}
