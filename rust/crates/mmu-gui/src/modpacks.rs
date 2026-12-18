//! Готовые сборки: окно установки (из каталога или из файла .mrpack), очередь загрузок — сборки качаются
//! по одной, чтобы не делить скорость; ход и «Повторить» — в карточках над уведомлениями.

use mmu_core::tr;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use mmu_core::config::{self, Profile};
use mmu_core::downloads::{self, State};
use mmu_core::modpack::{self, FileErrors, PackPlan, Target};
use mmu_core::modpack_manual;
use mmu_core::{official, ops, transfer};
use mmu_core::modrinth::Client;
use mmu_core::view::format_size;
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, with_app, App};
use crate::{AppWindow, JobItem};

const FOLDER_TEXT: &str = "Папка на диске (для своего лаунчера)";

pub(crate) type Work = Box<dyn FnOnce() + Send>;

struct Dialog {
    project_id: String,
    title: String,
    plan: Option<PackPlan>,
    generation: u64,
}

/// Что можно повторить: файлы, которые не скачались.
pub(crate) struct Retry {
    pub(crate) plan: PackPlan,
    pub(crate) game_dir: PathBuf,
    pub(crate) failed: Vec<String>,
    /// Текст карточки после успешной докачки
    pub(crate) ready: String,
}

pub(crate) struct Job {
    pub(crate) id: i32,
    pub(crate) title: String,
    pub(crate) state: i32,
    pub(crate) text: String,
    pub(crate) progress: f32,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) profile: Option<String>,
    pub(crate) retry: Option<Retry>,
    /// Файлы «только с сайта», которые ещё не скачаны: (сборка, папка игры)
    pub(crate) manual: Option<(PackPlan, PathBuf)>,
    /// Эта же работа на странице «Загрузки»
    pub(crate) dl: Arc<downloads::Job>,
}

pub struct ModpackState {
    dialog: Option<Dialog>,
    pub(crate) generation: u64,
    /// (ключ лаунчера, папка экземпляров); последний пункт списка — «Папка на диске»
    targets: Vec<(String, PathBuf)>,
    jobs: Vec<Job>,
    next_id: i32,
    queue: Sender<(Arc<downloads::Job>, Work)>,
    rows: Rc<VecModel<JobItem>>,
    /// Окно обновления или проверки поставленной сборки
    pub(crate) task: Option<crate::modpack_tools::Task>,
    /// Сборки, у которых уже искали новую версию в этом запуске
    pub(crate) update_checked: HashSet<String>,
}

impl ModpackState {
    pub fn new() -> Self {
        let (queue, jobs) = channel::<(Arc<downloads::Job>, Work)>();
        // По одной; следующая — та, что выше в очереди на странице «Загрузки» (её можно двигать)
        std::thread::spawn(move || {
            let mut pending: Vec<(Arc<downloads::Job>, Work)> = Vec::new();
            loop {
                if pending.is_empty() {
                    match jobs.recv() {
                        Ok(work) => pending.push(work),
                        Err(_) => break,
                    }
                }
                pending.extend(jobs.try_iter());
                let manager = downloads::manager();
                let next = (0..pending.len()).min_by_key(|&i| manager.position(pending[i].0.id)).unwrap_or(0);
                let (dl, work) = pending.remove(next);
                dl.start_now();
                downloads::with_job(Some(dl), work);
            }
        });
        Self {
            dialog: None,
            generation: 0,
            targets: Vec::new(),
            jobs: Vec::new(),
            next_id: 1,
            queue,
            rows: Rc::new(VecModel::default()),
            task: None,
            update_checked: HashSet::new(),
        }
    }
}

fn default_folder() -> PathBuf {
    // Латиница: Java не любит кириллицу в путях
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("MinecraftModpacks")
}

pub(crate) fn loader_name(loader: Option<&str>) -> &'static str {
    match loader {
        Some("fabric") => "Fabric",
        Some("quilt") => "Quilt",
        Some("forge") => "Forge",
        Some("neoforge") => "NeoForge",
        _ => "?",
    }
}

fn target_text(kind: &str, loader: Option<&str>) -> String {
    match kind {
        "prism" => tr!("Prism Launcher — «Играть» работает сразу").into(),
        "multimc" => "MultiMC".into(),
        "official" if loader.is_some_and(official::is_installer_loader) => tr!("Minecraft Launcher — своя установка · нужна Java").into(),
        "official" => tr!("Minecraft Launcher — своя установка").into(),
        "modrinth" => tr!("Modrinth App (закройте его на время установки)").into(),
        "curseforge" => tr!("CurseForge App — архив для импорта").into(),
        other => tr!("{0} — новая сборка", modpack::launcher_title(other)),
    }
}

impl App {
    /// Куда можно поставить: лаунчеры на компьютере; Minecraft Launcher — когда известен загрузчик сборки.
    fn refresh_targets(&mut self, plan: Option<&PackPlan>) {
        let ui = ui_of(self);
        let chosen = self.modpacks.targets.get(ui.get_mp_target() as usize).map(|(k, _)| k.clone());
        let loader = plan.and_then(|p| p.loader.as_deref());
        let official_ok = plan.is_some_and(|p| official::can_install(p.loader.as_deref()) && p.loader_version.is_some());
        self.modpacks.targets = transfer::available_launchers().into_iter().filter(|(k, _)| k != "official" || official_ok).collect();
        let mut targets: Vec<SharedString> = self.modpacks.targets.iter().map(|(k, _)| target_text(k, loader).into()).collect();
        targets.push(mmu_core::i18n::tr(FOLDER_TEXT).into());
        ui.set_mp_targets(ModelRc::new(VecModel::from(targets)));
        let has_instances = self.modpacks.targets.iter().any(|(k, _)| k == "prism" || k == "multimc");
        let index = match chosen {
            _ if plan.is_some() && official_ok && !has_instances => self.modpacks.targets.iter().position(|(k, _)| k == "official"),
            Some(kind) => self.modpacks.targets.iter().position(|(k, _)| *k == kind),
            None => None,
        };
        let folder_was = ui.get_mp_folder_chosen();
        let index = index.unwrap_or(if folder_was { self.modpacks.targets.len() } else { 0 });
        ui.set_mp_target(index as i32);
    }

    fn modpack_dialog_reset(&mut self, title: &str) {
        let ui = ui_of(self);
        self.modpacks.targets.clear();
        ui.set_mp_folder_chosen(false);
        ui.set_mp_target(0);
        self.refresh_targets(None);
        ui.set_mp_title(title.into());
        ui.set_mp_info(tr!("Скачиваем сборку и смотрим, что внутри…").into());
        ui.set_mp_preparing(true);
        ui.set_mp_can_install(false);
        ui.set_mp_error(SharedString::new());
        ui.set_mp_name(title.into());
        ui.set_mp_target(0);
        ui.set_mp_folder(default_folder().display().to_string().into());
        ui.set_mp_own_folder(true);
        ui.set_mp_loader_here(false);
        self.modpack_target_chosen(ui.get_mp_target() as usize);
        ui.set_mp_visible(true);
    }

    /// «Установить» у сборки в каталоге.
    pub fn open_modpack(&mut self, project_id: &str, title: &str) {
        self.modpacks.generation += 1;
        let generation = self.modpacks.generation;
        self.modpacks.dialog = Some(Dialog { project_id: project_id.into(), title: title.into(), plan: None, generation });
        self.modpack_dialog_reset(title);
        let project_id = project_id.to_string();
        let game = ui_of(self).get_cat_only_version().then(|| self.config.profile().game_version.clone());
        std::thread::spawn(move || {
            let client = Client::default();
            let result = (|| {
                let release = modpack::latest_release(client.agent(), &project_id, game.as_deref())?;
                let path = modpack::download_pack(client.agent(), &release, &config::data_dir().join("modpacks"), &AtomicBool::new(false))?;
                let mut plan = modpack::load_plan(&path)?;
                plan.source = Some(release);
                if !plan.manual().is_empty() {
                    modpack_manual::resolve_manual(&client, &mut plan);
                }
                Ok::<_, anyhow::Error>(plan)
            })();
            post(move |app| app.modpack_prepared(generation, result));
        });
    }

    /// Файл сборки (.mrpack или .zip CurseForge) с диска (кнопка «Из файла…» или двойной щелчок по файлу).
    pub fn open_modpack_file(&mut self, path: &Path) {
        self.modpacks.generation += 1;
        let generation = self.modpacks.generation;
        let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        self.modpacks.dialog = Some(Dialog { project_id: String::new(), title: title.clone(), plan: None, generation });
        self.modpack_dialog_reset(&title);
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let result = modpack::load_plan(&path).map(|mut plan| {
                if !plan.manual().is_empty() {
                    modpack_manual::resolve_manual(&Client::default(), &mut plan);
                }
                plan
            });
            post(move |app| app.modpack_prepared(generation, result));
        });
    }

    fn modpack_prepared(&mut self, generation: u64, result: anyhow::Result<PackPlan>) {
        let ui = ui_of(self);
        let Some(dialog) = self.modpacks.dialog.as_mut().filter(|d| d.generation == generation) else { return };
        ui.set_mp_preparing(false);
        match result {
            Ok(plan) => {
                let mut text = String::new();
                if !plan.version.is_empty() {
                    text.push_str(&tr!("Версия сборки {0}. ", plan.version));
                }
                text.push_str(&tr!("Minecraft {0} · {1} {2} · файлов: {3}", plan.game_version.as_deref().unwrap_or("?"), loader_name(plan.loader.as_deref()), plan.loader_version.as_deref().unwrap_or(""), plan.files.len()));
                let size = plan.size();
                if size > 0 {
                    text.push_str(&tr!(" · займёт около {0}", format_size(size)));
                }
                if plan.from_modrinth > 0 {
                    text.push_str(&tr!(". Файлов «только с сайта» нашлось на Modrinth (те же самые) — {0}, скачаем сами", plan.from_modrinth));
                }
                let manual = plan.manual().len();
                if manual > 0 {
                    text.push_str(&tr!(". Автор разрешает скачивать {0} {1} только с сайта CurseForge — после установки откроем окно, где их легко докачать", manual, if manual == 1 { tr!("файл") } else { tr!("файла(ов)") }));
                }
                if dialog.title.is_empty() || dialog.project_id.is_empty() {
                    ui.set_mp_title(plan.name.as_str().into());
                    ui.set_mp_name(plan.name.as_str().into());
                    dialog.title = plan.name.clone();
                }
                ui.set_mp_info(text.into());
                ui.set_mp_can_install(plan.game_version.is_some());
                if plan.game_version.is_none() {
                    ui.set_mp_error(tr!("В сборке не указана версия Minecraft — поставить её не получится.").into());
                }
                dialog.plan = Some(plan.clone());
                self.refresh_targets(Some(&plan));
                let target = ui.get_mp_target() as usize;
                self.modpack_target_chosen(target);
            }
            Err(e) => {
                ui.set_mp_info(SharedString::new());
                ui.set_mp_error(tr!("Не удалось подготовить сборку: {0}", format!("{:#}", e)).into());
            }
        }
    }

    pub fn modpack_target_chosen(&mut self, index: usize) {
        let ui = ui_of(self);
        let folder = index >= self.modpacks.targets.len();
        ui.set_mp_folder_chosen(folder);
        let plan = self.modpacks.dialog.as_ref().and_then(|d| d.plan.as_ref());
        let loader = plan.map(|p| format!("{} {}", loader_name(p.loader.as_deref()), p.loader_version.as_deref().unwrap_or(""))).unwrap_or_default();
        let has_loader = plan.is_some_and(|p| p.loader.is_some() && p.loader_version.is_some());
        ui.set_mp_loader_here_enabled(has_loader);
        if !has_loader {
            ui.set_mp_loader_here(false);
        }
        let hint = if folder {
            let mut text = if ui.get_mp_own_folder() {
                tr!("Внутри появится папка сборки — она и будет папкой игры.").to_string()
            } else {
                tr!("Моды, настройки и карты лягут прямо в эту папку (в mods, config, saves…).").to_string()
            };
            if ui.get_mp_loader_here() {
                text.push_str(&tr!(" Загрузчик {0} появится в списке версий лаунчера (Legacy Launcher, TLauncher и похожих).", loader.trim()));
            } else {
                text.push_str(&tr!(" Загрузчик ({0}) поставьте в лаунчере сами, указав эту папку как папку игры.", loader.trim()));
            }
            text
        } else {
            let kind = self.modpacks.targets[index].0.clone();
            match kind.as_str() {
                "curseforge" => tr!("Архив появится в папке «Загрузки». В CurseForge App: «Создать профиль» → «Импорт» → выберите этот архив.").to_string(),
                "official" => tr!("Появится новая установка в Minecraft Launcher со своей папкой игры — загрузчик ({0}) программа поставит сама.", loader.trim()),
                "modrinth" => tr!("Сборка появится в Modrinth App — при первом запуске оно само скачает Minecraft и загрузчик. Закройте приложение на время установки.").to_string(),
                _ => tr!("Сборка появится в {0} сразу — с нужными версиями Minecraft и загрузчика{1}.", modpack::launcher_title(&kind), if loader.trim().is_empty() { String::new() } else { format!(" ({})", loader.trim()) }),
            }
        };
        ui.set_mp_hint(hint.into());
    }

    pub fn modpack_browse(&mut self) {
        let ui = ui_of(self);
        let start = PathBuf::from(ui.get_mp_folder().as_str());
        let mut picker = rfd::FileDialog::new().set_title(tr!("Куда поставить сборку"));
        if start.is_dir() {
            picker = picker.set_directory(&start);
        }
        if let Some(path) = picker.pick_folder() {
            // Выбрали конкретную папку — ставим прямо в неё; папка лаунчера с versions — загрузчик туда же
            ui.set_mp_own_folder(path == default_folder());
            ui.set_mp_loader_here(ui.get_mp_loader_here_enabled() && transfer::looks_like_launcher_dir(&path));
            ui.set_mp_folder(path.display().to_string().into());
            self.modpack_target_chosen(ui.get_mp_target() as usize);
        }
    }

    pub fn modpack_cancel(&mut self) {
        self.modpacks.dialog = None;
        self.modpacks.generation += 1;
        ui_of(self).set_mp_visible(false);
    }

    pub fn modpack_install(&mut self) {
        let ui = ui_of(self);
        let Some(dialog) = self.modpacks.dialog.as_ref() else { return };
        let Some(plan) = dialog.plan.clone() else { return };
        let name = ui.get_mp_name().trim().to_string();
        let name = if name.is_empty() { plan.name.clone() } else { name };
        let index = ui.get_mp_target() as usize;
        let target = if let Some((kind, root)) = self.modpacks.targets.get(index) {
            if kind == "modrinth" && mmu_core::modrinth_app::running() {
                ui.set_mp_error(tr!("Закройте Modrinth App — пока оно открыто, новую сборку в него не добавить.").into());
                return;
            }
            match transfer::make_target(kind, root, &name) {
                Ok(target) => target,
                Err(e) => {
                    ui.set_mp_error(format!("{e:#}").into());
                    return;
                }
            }
        } else {
            let folder = ui.get_mp_folder().trim().to_string();
            if folder.is_empty() {
                ui.set_mp_error(tr!("Укажите папку для сборки.").into());
                return;
            }
            let own = ui.get_mp_own_folder();
            let target = modpack::folder_target(Path::new(&folder), &name, own, ui.get_mp_loader_here());
            if !own && modpack::folder_has_mods(Path::new(&folder)) {
                let (project_id, title) = (dialog.project_id.clone(), dialog.title.clone());
                self.confirm(
                    tr!("Папка уже занята"),
                    &tr!("В папке «{0}» уже есть моды. Поставить сборку прямо сюда? Файлы с такими же именами заменятся, остальные останутся.", folder),
                    tr!("Поставить сюда"),
                    false,
                    move |app| app.modpack_start(plan, target, project_id, title),
                );
                return;
            }
            target
        };
        let (project_id, title) = (dialog.project_id.clone(), dialog.title.clone());
        let need = plan.size();
        let place = target.curseforge_zip.clone().unwrap_or_else(|| target.game_dir.clone());
        if let Some(free) = transfer::free_space(&place).filter(|&free| need > 0 && (free as f64) < need as f64 * 1.1) {
            self.confirm(
                tr!("Мало места на диске"),
                &tr!("Сборке нужно около {0}, а на диске свободно {1}. Установка может оборваться на середине. Всё равно ставить?", format_size(need), format_size(free)),
                tr!("Ставить"),
                false,
                move |app| app.modpack_start(plan, target, project_id, title),
            );
            return;
        }
        self.modpack_start(plan, target, project_id, title);
    }

    fn modpack_start(&mut self, plan: PackPlan, mut target: Target, project_id: String, title: String) {
        self.modpacks.dialog = None;
        ui_of(self).set_mp_visible(false);
        let id = self.modpacks.next_id;
        self.modpacks.next_id += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let waiting = self.modpacks.jobs.iter().any(|j| j.state <= 1);
        let name = target.name.clone();
        let dl = self.track(&tr!("Сборка «{0}»", name), "modpack", cancel.clone());
        if waiting {
            dl.wait_in_queue();
        }
        self.modpacks.jobs.push(Job {
            dl,
            id,
            title: tr!("Сборка «{0}»", name),
            state: 0,
            text: if waiting { tr!("Ждёт очереди — сначала докачается предыдущая сборка").into() } else { tr!("Готовим…").into() },
            progress: -1.0,
            cancel: cancel.clone(),
            profile: None,
            retry: None,
            manual: None,
        });
        self.refresh_jobs();
        self.log(&tr!("Установка сборки «{0}» → {1}", name, target.game_dir.display()));
        self.queue_work(id, Box::new(move || {
            if cancel.load(Ordering::Relaxed) {
                post(move |app| app.job_finished(id, Err(anyhow::anyhow!(tr!("отменено"))), None));
                return;
            }
            post(move |app| app.job_progress(id, 0, 0, tr!("Готовим сборку…").into()));
            let client = Client::default();
            let progress = move |done: usize, total: usize, text: &str| {
                let text = text.to_string();
                post(move |app| app.job_progress(id, done, total, text));
            };
            let result = modpack::install(client.agent(), &plan, &mut target, &project_id, &title, &progress, &cancel);
            if result.is_err() {
                if let Some(dir) = target.cleanup_dir() {
                    let _ = std::fs::remove_dir_all(dir); // Папка новая — убираем начатое
                }
            }
            post(move |app| app.job_finished(id, result, Some((plan, target))));
        }));
    }

    /// Новая карточка в очереди сборок: (id, флаг отмены).
    pub(crate) fn new_job(&mut self, title: String, profile: Option<String>) -> (i32, Arc<AtomicBool>) {
        let id = self.modpacks.next_id;
        self.modpacks.next_id += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let waiting = self.modpacks.jobs.iter().any(|j| j.state <= 1);
        let dl = self.track(&title, "modpack", cancel.clone());
        if waiting {
            dl.wait_in_queue();
        }
        self.modpacks.jobs.push(Job {
            dl,
            id,
            title,
            state: 0,
            text: if waiting { tr!("Ждёт очереди — сначала закончится предыдущая сборка").into() } else { tr!("Готовим…").into() },
            progress: -1.0,
            cancel: cancel.clone(),
            profile,
            retry: None,
            manual: None,
        });
        self.refresh_jobs();
        (id, cancel)
    }

    /// Работа в общей очереди сборок (по одной: не делят скорость и не мешают друг другу).
    pub(crate) fn queue_work(&self, id: i32, work: Work) {
        let Some(card) = self.modpacks.jobs.iter().find(|j| j.id == id) else { return };
        let _ = self.modpacks.queue.send((card.dl.clone(), work));
    }

    /// Карточка сборки для загрузки со страницы «Загрузки».
    pub(crate) fn card_of(&self, dl_id: u64) -> Option<i32> {
        self.modpacks.jobs.iter().find(|j| j.dl.id == dl_id).map(|j| j.id)
    }

    pub(crate) fn job(&mut self, id: i32) -> Option<&mut Job> {
        self.modpacks.jobs.iter_mut().find(|j| j.id == id)
    }

    pub(crate) fn job_progress(&mut self, id: i32, done: usize, total: usize, text: String) {
        let Some(job) = self.job(id) else { return };
        job.state = 1;
        job.progress = if total > 0 { done as f32 / total as f32 } else { 0.0 };
        job.text = if total > 0 { tr!("{0} из {1}: {2}", done, total, text) } else { text };
        self.refresh_jobs();
    }

    fn job_finished(&mut self, id: i32, result: anyhow::Result<FileErrors>, done: Option<(PackPlan, Target)>) {
        let cancelled = self.job(id).map(|j| j.cancel.load(Ordering::Relaxed)).unwrap_or(false);
        match result {
            Ok(errors) => {
                let Some((plan, target)) = done else { return };
                if let Some(zip) = target.curseforge_zip.clone() {
                    // Сборку поставит CurseForge App из архива — в наш список она попадёт сама
                    let mut text = tr!("Архив готов: {0}. В CurseForge App: «Создать профиль» → «Импорт» → выберите этот файл.", zip.display());
                    if !errors.is_empty() {
                        text.push_str(&tr!(" Не скачалось файлов: {0}.", errors.len()));
                    }
                    self.toast_with(&text, if errors.is_empty() { 1 } else { 2 }, tr!("Показать"), 30, move |_| ops::show_in_explorer(&zip));
                    if let Some(job) = self.job(id) {
                        job.state = if errors.is_empty() { 2 } else { 3 };
                        job.text = if errors.is_empty() { tr!("Архив для CurseForge App готов").into() } else { tr!("Не скачалось файлов: {0}", errors.len()) };
                    }
                    self.refresh_jobs();
                    return;
                }
                let profile = self.add_modpack_profile(&plan, &target);
                let where_text = match &target.instance_dir {
                    _ if matches!(target.source.as_str(), "official" | "modrinth") => tr!("в {0}", modpack::launcher_title(&target.source)),
                    _ if !target.version_id.is_empty() => tr!("в {0} — загрузчик в списке версий лаунчера", target.game_dir.display()),
                    Some(_) => tr!("в {0}", modpack::launcher_title(&target.source)),
                    None => tr!("в {0}. Поставьте загрузчик {1} {2} в лаунчере и укажите эту папку как папку игры", target.game_dir.display(), loader_name(plan.loader.as_deref()), plan.loader_version.as_deref().unwrap_or("")),
                };
                if errors.is_empty() {
                    self.toast(&tr!("Сборка «{0}» установлена {1}.", profile, where_text), 1);
                } else {
                    self.toast(&tr!("«{0}»: не скачалось файлов — {1}. Нажмите «Повторить» в карточке загрузки.", profile, errors.len()), 2);
                }
                self.refresh_hits(); // «Установлено» у сборки в каталоге
                let failed: Vec<String> = errors.iter().map(|(p, _)| p.clone()).collect();
                for (path, error) in &errors {
                    self.log(&tr!("Сборка «{0}»: не скачался {1}: {2}", profile, path, error));
                }
                let game_dir = target.game_dir.clone();
                let ready_in_launcher = target.instance_dir.is_some() || !target.version_id.is_empty() || target.modrinth_root.is_some();
                let ready = match (ready_in_launcher, plan.loader.as_deref()) {
                    (true, _) => tr!("Установлена — готова к игре").to_string(),
                    (false, None) => tr!("Установлена — укажите эту папку в лаунчере").to_string(),
                    (false, loader) => tr!("Установлена — поставьте {0} в лаунчере", loader_name(loader)),
                };
                let manual_left = modpack_manual::still_missing(&plan.files, &game_dir).len();
                if manual_left > 0 && failed.is_empty() {
                    let name = profile.clone();
                    self.toast_with(
                        &tr!("«{0}»: {1} файл(ов) автор разрешает скачать только с сайта CurseForge.", profile, manual_left),
                        2,
                        tr!("Скачать вручную"),
                        30,
                        move |app| app.job_manual(id, &name),
                    );
                }
                if let Some(job) = self.job(id) {
                    job.profile = Some(profile);
                    if failed.is_empty() && manual_left > 0 {
                        job.state = 4;
                        job.text = tr!("Нужно скачать вручную: {0} — нажмите «Повторить»", manual_left);
                        job.manual = Some((plan, game_dir));
                    } else if failed.is_empty() {
                        job.state = 2;
                        job.text = ready;
                        job.retry = None;
                    } else {
                        job.state = 4;
                        job.text = tr!("Не скачалось файлов: {0}", failed.len());
                        job.retry = Some(Retry { plan, game_dir, failed, ready });
                    }
                }
            }
            Err(e) => {
                let text = if cancelled { tr!("Отменено").to_string() } else { tr!("Не установлена: {0}", format!("{:#}", e)) };
                if !cancelled {
                    let title = self.job(id).map(|j| j.title.clone()).unwrap_or_default();
                    self.toast(&format!("{title}: {e:#}"), 3);
                }
                if let Some(job) = self.job(id) {
                    job.state = 3;
                    job.text = text;
                }
            }
        }
        self.refresh_jobs();
    }

    /// Новая сборка в списке программы (как в Python-версии: ручной режим, версии из сборки).
    fn add_modpack_profile(&mut self, plan: &PackPlan, target: &Target) -> String {
        let base = if target.name.is_empty() { plan.name.clone() } else { target.name.clone() };
        let name = self.config.unique_name(&base);
        let profile = Profile {
            mods_path: target.game_dir.display().to_string(),
            game_version: plan.game_version.clone().unwrap_or_default(),
            loader: plan.loader.clone().unwrap_or_else(|| "fabric".into()),
            loader_version: plan.loader_version.clone().unwrap_or_default(),
            manual_mode: true,
            source: target.source.clone(),
            ..Default::default()
        };
        let mut profile = profile;
        if !target.launcher_id.is_empty() {
            profile.extra.insert("launcher_id".into(), target.launcher_id.clone().into());
        }
        self.drop_placeholder();
        self.config.profiles.insert(name.clone(), profile);
        if !self.busy {
            self.config.current_profile = name.clone();
            self.save_config();
            self.open_profile();
        } else {
            self.save_config();
            self.refresh_profiles();
        }
        name
    }

    pub fn job_cancel(&mut self, id: i32) {
        if let Some(job) = self.job(id) {
            job.cancel.store(true, Ordering::Relaxed);
            job.text = tr!("Отменяем…").into();
        }
        self.refresh_jobs();
    }

    pub fn job_close(&mut self, id: i32) {
        self.modpacks.jobs.retain(|j| j.id != id);
        self.refresh_jobs();
    }

    pub fn job_open(&mut self, id: i32) {
        let Some(name) = self.job(id).and_then(|j| j.profile.clone()) else { return };
        if let Some(index) = self.config.profiles.get_index_of(&name) {
            self.choose_profile(index);
            ui_of(self).set_page(0);
        }
    }

    /// Окно файлов «только с сайта» для карточки сборки.
    pub(crate) fn job_manual(&mut self, id: i32, title: &str) {
        let Some((plan, game_dir)) = self.job(id).and_then(|j| j.manual.clone()) else { return };
        let items = plan.manual().into_iter().cloned().collect();
        self.open_manual_files(title, items, game_dir, plan.substitutes.clone(), move |app, left| {
            if let Some(job) = app.job(id) {
                if left == 0 {
                    job.state = 2;
                    job.text = tr!("Установлена — все файлы на месте").into();
                    job.manual = None;
                } else {
                    job.text = tr!("Нужно скачать вручную: {0} — нажмите «Повторить»", left);
                }
            }
            app.refresh_jobs();
            if left == 0 {
                app.forget_results();
            }
        });
    }

    /// «Повторить»: докачать файлы сборки, которые не скачались.
    pub fn job_retry(&mut self, id: i32) {
        let Some(job) = self.job(id) else { return };
        if job.retry.is_none() && job.manual.is_some() {
            let title = job.profile.clone().unwrap_or_else(|| job.title.clone());
            return self.job_manual(id, &title);
        }
        let Some(retry) = job.retry.take() else { return };
        job.state = 0;
        job.text = tr!("Ждёт очереди…").into();
        job.dl.restart(&job.dl.failed_keys()); // Снимает и отмену: флаг у карточки и загрузки общий
        let cancel = job.cancel.clone();
        self.refresh_jobs();
        self.queue_work(id, Box::new(move || {
            let client = Client::default();
            let progress = move |done: usize, total: usize, text: &str| {
                let text = text.to_string();
                post(move |app| app.job_progress(id, done, total, text));
            };
            let result = modpack::download_files(client.agent(), &retry.plan, &retry.game_dir, &retry.failed, &progress, &cancel);
            post(move |app| app.job_retried(id, result, retry));
        }));
    }

    fn job_retried(&mut self, id: i32, result: anyhow::Result<FileErrors>, mut retry: Retry) {
        let Some(job) = self.job(id) else { return };
        match result {
            Ok(errors) if errors.is_empty() => {
                job.state = 2;
                job.text = retry.ready;
            }
            Ok(errors) => {
                job.state = 4;
                job.text = tr!("Не скачалось файлов: {0}", errors.len());
                retry.failed = errors.into_iter().map(|(p, _)| p).collect();
                job.retry = Some(retry);
            }
            Err(e) => {
                job.state = 4;
                job.text = if job.cancel.load(Ordering::Relaxed) { tr!("Отменено").into() } else { tr!("Ошибка: {0}", format!("{:#}", e)) };
                job.retry = Some(retry);
            }
        }
        self.refresh_jobs();
    }

    pub(crate) fn refresh_jobs(&mut self) {
        // Итог карточки — и на странице «Загрузки»
        for j in &self.modpacks.jobs {
            match j.state {
                2 => j.dl.finish(State::Done, &j.text),
                3 => j.dl.finish(if j.cancel.load(Ordering::Relaxed) { State::Cancelled } else { State::Failed }, &j.text),
                4 => {
                    j.dl.set_retryable(j.retry.is_some());
                    j.dl.finish(State::Failed, &j.text);
                }
                _ => {}
            }
        }
        let rows: Vec<JobItem> = self
            .modpacks
            .jobs
            .iter()
            .map(|j| JobItem { id: j.id, title: j.title.as_str().into(), text: j.text.as_str().into(), progress: j.progress, state: j.state })
            .collect();
        self.modpacks.rows.set_vec(rows);
        ui_of(self).set_jobs(ModelRc::from(self.modpacks.rows.clone()));
    }

    /// Сборки из каталога, которые уже стоят (по запомненному составу в папках сборок).
    pub fn installed_modpacks(&self) -> HashSet<String> {
        self.config
            .profiles
            .values()
            .filter(|p| !p.mods_path.is_empty())
            .filter_map(|p| modpack::load_state(&p.game_dir()))
            .filter_map(|s| s["project_id"].as_str().map(str::to_string))
            .collect()
    }
}

pub fn connect(ui: &AppWindow) {
    ui.on_mp_target_chosen(|i| { with_app(|a| a.modpack_target_chosen(i as usize)); });
    ui.on_mp_browse(|| { with_app(|a| a.modpack_browse()); });
    ui.on_mp_install(|| { with_app(|a| a.modpack_install()); });
    ui.on_mp_cancel(|| { with_app(|a| a.modpack_cancel()); });
    ui.on_job_cancel(|id| { with_app(|a| a.job_cancel(id)); });
    ui.on_job_retry(|id| { with_app(|a| a.job_retry(id)); });
    ui.on_job_close(|id| { with_app(|a| a.job_close(id)); });
    ui.on_job_open(|id| { with_app(|a| a.job_open(id)); });
}
