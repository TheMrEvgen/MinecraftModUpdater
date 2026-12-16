//! Окно Minecraft Mod Updater (alpha): выбор сборки, проверка, обновление и откат.
//! Тяжёлая работа идёт в отдельном потоке, окно обновляется через `invoke_from_event_loop`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use mmu_core::detect;
use mmu_core::install;
use mmu_core::modrinth::Client;
use mmu_core::scan::{self, ScanOptions, ScanReport};
use mmu_core::transaction::{self, Transaction};
use mmu_core::{Channel, Loader, ModEntry, Status};
use slint::{ModelRc, SharedString, VecModel, Weak};

slint::include_modules!();

const LOADERS: [Loader; 4] = [Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge];
const CHANNELS: [Channel; 3] = [Channel::Release, Channel::Beta, Channel::Alpha];

/// Результат последней проверки — нужен кнопке «Обновить всё».
#[derive(Default)]
struct Last {
    mods_dir: PathBuf,
    report: Option<ScanReport>,
}

fn row(e: &ModEntry) -> ModRow {
    let kind = match e.status {
        Status::UpToDate => 0,
        Status::UpdateAvailable => 1,
        Status::WrongGame => 2,
        Status::NotFound => 3,
        Status::Duplicate => 4,
    };
    let note = match (&e.reason, &e.duplicate_of) {
        (Some(reason), _) => reason.clone(),
        (_, Some(main)) => format!("копия {main}"),
        _ => e.file_name.clone(),
    };
    ModRow {
        name: e.name.as_str().into(),
        version: e.current_version().into(),
        new_version: e.new_version().unwrap_or_default().into(),
        status: e.status.title().into(),
        kind,
        note: note.into(),
        disabled: e.disabled,
    }
}

fn summary(report: &ScanReport) -> String {
    format!(
        "Модов: {} · обновлений: {} · не для этой версии: {} · не найдено: {} · дубликатов: {}",
        report.entries.len(),
        report.count(Status::UpdateAvailable),
        report.count(Status::WrongGame),
        report.count(Status::NotFound),
        report.count(Status::Duplicate)
    )
}

/// Выполнить в потоке окна (из рабочего потока).
fn on_ui(ui: &Weak<AppWindow>, f: impl FnOnce(AppWindow) + Send + 'static) {
    let _ = ui.upgrade_in_event_loop(f);
}

/// Подставляет версию игры и загрузчик, определённые по папке.
fn apply_detected(ui: &AppWindow, path: &Path) {
    let found = detect::detect(path);
    if let Some(game) = found.game_version {
        ui.set_game_version(game.into());
    }
    if let Some(loader) = found.loader {
        ui.set_loader_index(LOADERS.iter().position(|l| *l == loader).unwrap_or(0) as i32);
    }
    ui.set_can_rollback(!transaction::list(&found.mods_dir).is_empty());
}

fn start_scan(ui: &AppWindow, last: &Arc<Mutex<Last>>) {
    let path = PathBuf::from(ui.get_path().as_str());
    let game_version = ui.get_game_version().trim().to_string();
    if game_version.is_empty() {
        ui.set_status_text("Укажите версию игры.".into());
        return;
    }
    let options = ScanOptions {
        game_version,
        loader: LOADERS[ui.get_loader_index().clamp(0, 3) as usize],
        channel: CHANNELS[ui.get_channel_index().clamp(0, 2) as usize],
    };
    let mods_dir = detect::detect(&path).mods_dir;
    if !mods_dir.is_dir() {
        ui.set_status_text(format!("Папка mods не найдена: {}", mods_dir.display()).into());
        return;
    }
    ui.set_busy(true);
    ui.set_summary(SharedString::new());
    let weak = ui.as_weak();
    let last = last.clone();
    std::thread::spawn(move || {
        let progress_ui = weak.clone();
        let progress = move |message: &str| {
            let message = SharedString::from(message);
            on_ui(&progress_ui, move |ui| ui.set_status_text(message));
        };
        let result = scan::scan(&mods_dir, &options, &Client::default(), &progress);
        let can_rollback = !transaction::list(&mods_dir).is_empty();
        match result {
            Ok(report) => {
                let rows: Vec<ModRow> = report.entries.iter().map(row).collect();
                let updates = report.updates().count() as i32;
                let text = match (updates, report.warnings.first()) {
                    (_, Some(w)) => format!("⚠ {w}"),
                    (0, None) => "Обновлений нет.".to_string(),
                    (n, None) => format!("Можно обновить: {n}"),
                };
                let line = summary(&report);
                *last.lock().unwrap() = Last { mods_dir, report: Some(report) };
                on_ui(&weak, move |ui| {
                    ui.set_mods(ModelRc::new(VecModel::from(rows)));
                    ui.set_updates_count(updates);
                    ui.set_status_text(text.into());
                    ui.set_summary(line.into());
                    ui.set_can_rollback(can_rollback);
                    ui.set_busy(false);
                });
            }
            Err(e) => {
                let text = format!("Ошибка: {e:#}");
                on_ui(&weak, move |ui| {
                    ui.set_status_text(text.into());
                    ui.set_busy(false);
                });
            }
        }
    });
}

fn start_update(ui: &AppWindow, last: &Arc<Mutex<Last>>) {
    let (mods_dir, updates): (PathBuf, Vec<ModEntry>) = {
        let guard = last.lock().unwrap();
        let Some(report) = &guard.report else { return };
        (guard.mods_dir.clone(), report.updates().cloned().collect())
    };
    if updates.is_empty() {
        return;
    }
    let locked = install::locked_files(&updates);
    if !locked.is_empty() {
        ui.set_status_text(format!("Файлы заняты — закройте игру: {}", locked.join(", ")).into());
        return;
    }
    ui.set_busy(true);
    let weak = ui.as_weak();
    let last = last.clone();
    std::thread::spawn(move || {
        let client = Client::default();
        let refs: Vec<&ModEntry> = updates.iter().collect();
        let mut tx = Transaction::new(&mods_dir, "update");
        let progress_ui = weak.clone();
        let outcomes = install::update_all(
            client.agent(),
            &refs,
            &mods_dir,
            &mut tx,
            &move |done, total, name| {
                let text = SharedString::from(format!("Скачано {done}/{total}: {name}"));
                on_ui(&progress_ui, move |ui| ui.set_status_text(text));
            },
            &AtomicBool::new(false),
        );
        let failed: Vec<String> = updates
            .iter()
            .zip(&outcomes)
            .filter(|(_, o)| !o.is_ok())
            .map(|(e, o)| format!("{} ({o:?})", e.name))
            .collect();
        let ok = outcomes.len() - failed.len();
        let text = if failed.is_empty() {
            format!("Обновлено модов: {ok}. Проверяю ещё раз…")
        } else {
            format!("Обновлено: {ok}, не удалось: {}", failed.join(", "))
        };
        drop(last);
        on_ui(&weak, move |ui| {
            ui.set_busy(false);
            ui.set_status_text(text.into());
            if failed.is_empty() {
                ui.invoke_check();
            }
        });
    });
}

fn rollback(ui: &AppWindow) {
    let mods_dir = detect::detect(Path::new(ui.get_path().as_str())).mods_dir;
    let Some(last) = transaction::list(&mods_dir).into_iter().next() else {
        ui.set_can_rollback(false);
        return;
    };
    let question = format!(
        "Откатить операцию от {}?\n\nУстановленные ею файлы ({}) будут удалены, старые ({}) вернутся на место.",
        last.manifest.created.replace('T', " "),
        last.manifest.installed.len(),
        last.manifest.backed_up.len()
    );
    let confirmed = rfd::MessageDialog::new()
        .set_title("Откат")
        .set_description(question)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    if confirmed != rfd::MessageDialogResult::Yes {
        return;
    }
    let errors = transaction::rollback(&mods_dir, &last);
    if errors.is_empty() {
        ui.set_status_text("Откат выполнен. Проверяю ещё раз…".into());
        ui.invoke_check();
    } else {
        ui.set_status_text(format!("Откат с ошибками: {}", errors.join("; ")).into());
    }
    ui.set_can_rollback(!transaction::list(&mods_dir).is_empty());
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let last = Arc::new(Mutex::new(Last::default()));

    let instances = Rc::new(detect::prism_instances());
    let names: Vec<SharedString> = instances.iter().map(|(name, _)| name.as_str().into()).collect();
    ui.set_instances(ModelRc::new(VecModel::from(names)));

    {
        let weak = ui.as_weak();
        let instances = instances.clone();
        ui.on_instance_chosen(move |index| {
            let (Some(ui), Some((_, path))) = (weak.upgrade(), instances.get(index as usize)) else { return };
            ui.set_path(path.to_string_lossy().as_ref().into());
            apply_detected(&ui, path);
            ui.set_mods(ModelRc::default());
            ui.set_updates_count(0);
            ui.invoke_check();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_browse(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(folder) = rfd::FileDialog::new().set_title("Папка игры или mods").pick_folder() {
                ui.set_path(folder.to_string_lossy().as_ref().into());
                ui.set_instance_index(-1);
                apply_detected(&ui, &folder);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_path_accepted(move |text| {
            if let Some(ui) = weak.upgrade() {
                ui.set_instance_index(-1);
                apply_detected(&ui, Path::new(text.as_str()));
            }
        });
    }
    {
        let weak = ui.as_weak();
        let last = last.clone();
        ui.on_check(move || {
            if let Some(ui) = weak.upgrade() {
                start_scan(&ui, &last);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let last = last.clone();
        ui.on_update_all(move || {
            if let Some(ui) = weak.upgrade() {
                start_update(&ui, &last);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_rollback(move || {
            if let Some(ui) = weak.upgrade() {
                rollback(&ui);
            }
        });
    }

    // ModUpdater-alpha.exe <папка> — открыть и сразу проверить
    if let Some(arg) = std::env::args_os().nth(1) {
        let path = PathBuf::from(arg);
        ui.set_path(path.to_string_lossy().as_ref().into());
        if let Some(i) = instances.iter().position(|(_, p)| *p == path) {
            ui.set_instance_index(i as i32);
        }
        apply_detected(&ui, &path);
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_check();
            }
        });
    }

    ui.run()
}
