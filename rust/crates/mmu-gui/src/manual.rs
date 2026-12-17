//! Окно «Файлы, которые нужно скачать вручную»: файлы сборки CurseForge «только с сайта». Пока окно открыто,
//! программа раз в пару секунд смотрит «Загрузки» и кладёт скачанное браузером в сборку; если на Modrinth есть
//! похожий файл, его можно скачать оттуда (с честной пометкой, что он не тот же самый).

use mmu_core::tr;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use mmu_core::modpack::PackFile;
use mmu_core::modpack_manual::{self as manual, Substitute};
use mmu_core::modrinth::Client;
use mmu_core::ops;
use slint::{ModelRc, VecModel};

use crate::app::{post, ui_of, with_app, App};
use crate::{AppWindow, ManualRow};

const SCAN: Duration = Duration::from_secs(2);

/// Что сделать, когда окно закроют: (приложение, сколько файлов ещё не хватает).
type OnClose = Box<dyn FnOnce(&mut App, usize)>;

pub struct ManualState {
    items: Vec<PackFile>,
    game_dir: PathBuf,
    substitutes: BTreeMap<String, Substitute>,
    since: SystemTime,
    /// Путь в сборке → подпись «✓ …»
    done: HashMap<String, String>,
    busy: Vec<String>,
    scanning: bool,
    timer: slint::Timer,
    rows: Rc<VecModel<ManualRow>>,
    /// Что сделать, когда окно закроют (обновить карточку загрузки, перепроверить сборку)
    on_close: Option<OnClose>,
}

impl App {
    /// Открыть окно ручных файлов. `on_close(app, сколько ещё не хватает)`.
    pub(crate) fn open_manual_files(
        &mut self,
        title: &str,
        items: Vec<PackFile>,
        game_dir: PathBuf,
        substitutes: BTreeMap<String, Substitute>,
        on_close: impl FnOnce(&mut App, usize) + 'static,
    ) {
        if items.is_empty() {
            return;
        }
        let state = ManualState {
            items,
            game_dir,
            substitutes,
            since: manual::downloads_since(),
            done: HashMap::new(),
            busy: Vec::new(),
            scanning: false,
            timer: slint::Timer::default(),
            rows: Rc::new(VecModel::default()),
            on_close: Some(Box::new(on_close)),
        };
        state.timer.start(slint::TimerMode::Repeated, SCAN, || {
            with_app(|app| app.manual_scan());
        });
        let ui = ui_of(self);
        ui.set_mf_rows(ModelRc::from(state.rows.clone()));
        ui.set_mf_title(title.into());
        ui.set_mf_visible(true);
        self.manual = Some(state);
        self.manual_refresh();
        self.manual_scan();
    }

    fn manual_refresh(&mut self) {
        let Some(m) = self.manual.as_ref() else { return };
        let missing: Vec<String> = manual::still_missing(&m.items, &m.game_dir).iter().map(|f| f.path.clone()).collect();
        let rows: Vec<ManualRow> = m
            .items
            .iter()
            .map(|f| {
                let present = !missing.contains(&f.path);
                let status = match m.done.get(&f.path) {
                    Some(text) => text.clone(),
                    None if present => tr!("✓ на месте").into(),
                    None if m.busy.contains(&f.path) => tr!("качаем с Modrinth…").into(),
                    None => tr!("ждём в «Загрузках»").into(),
                };
                ManualRow {
                    name: if f.name.is_empty() { f.path.rsplit('/').next().unwrap_or(&f.path).into() } else { f.name.as_str().into() },
                    path: f.path.as_str().into(),
                    status: status.into(),
                    done: present || m.done.contains_key(&f.path),
                    has_page: !f.manual_url.is_empty(),
                    similar: m.substitutes.get(&f.path).map(|s| format!("{} {}", s.title, s.version)).unwrap_or_default().into(),
                    busy: m.busy.contains(&f.path),
                }
            })
            .collect();
        m.rows.set_vec(rows);
        let left = missing.len();
        let summary = if left == 0 {
            tr!("Все файлы на месте — сборка готова.").to_string()
        } else {
            tr!("Осталось скачать: {0} из {1}.", left, m.items.len())
        };
        if left == 0 {
            m.timer.stop();
        }
        ui_of(self).set_mf_summary(summary.into());
    }

    /// Раз в пару секунд: что из нужного появилось в «Загрузках» — кладём в сборку (в отдельном потоке: хеши).
    fn manual_scan(&mut self) {
        let Some(m) = self.manual.as_mut() else { return };
        if m.scanning {
            return;
        }
        let missing: Vec<PackFile> = manual::still_missing(&m.items, &m.game_dir).into_iter().cloned().collect();
        if missing.is_empty() {
            self.manual_refresh();
            return;
        }
        m.scanning = true;
        let (game_dir, since) = (m.game_dir.clone(), m.since);
        std::thread::spawn(move || {
            let refs: Vec<&PackFile> = missing.iter().collect();
            let picked = manual::pick_downloads(&refs, &game_dir, &manual::downloads_folder(), since);
            post(move |app| {
                let Some(m) = app.manual.as_mut() else { return };
                m.scanning = false;
                for path in picked {
                    m.done.insert(path, tr!("✓ взят из «Загрузок»").into());
                }
                app.manual_refresh();
            });
        });
    }

    fn manual_page(&mut self, index: usize) {
        if let Some(f) = self.manual.as_ref().and_then(|m| m.items.get(index)) {
            if !f.manual_url.is_empty() {
                ops::open(&f.manual_url);
            }
        }
    }

    fn manual_open_all(&mut self) {
        let Some(m) = self.manual.as_ref() else { return };
        for f in manual::still_missing(&m.items, &m.game_dir) {
            if !f.manual_url.is_empty() {
                ops::open(&f.manual_url);
            }
        }
    }

    fn manual_similar(&mut self, index: usize) {
        let Some(m) = self.manual.as_ref() else { return };
        let Some(item) = m.items.get(index).cloned() else { return };
        let Some(sub) = m.substitutes.get(&item.path).cloned() else { return };
        let text = tr!("Скачать «{0}» {1} с Modrinth вместо файла из сборки?\n\nЭто не тот же самый файл: автор сборки выбрал другую его \
             сборку. Обычно такой файл подходит, но если игра поведёт себя странно — скачайте оригинал с CurseForge.", sub.title, sub.version);
        self.confirm(tr!("Похожий файл с Modrinth"), &text, tr!("Скачать с Modrinth"), false, move |app| {
            let Some(m) = app.manual.as_mut() else { return };
            m.busy.push(item.path.clone());
            let game_dir = m.game_dir.clone();
            app.manual_refresh();
            std::thread::spawn(move || {
                let result = manual::download_similar(Client::default().agent(), &item, &sub, &game_dir);
                post(move |app| {
                    let Some(m) = app.manual.as_mut() else { return };
                    m.busy.retain(|p| p != &item.path);
                    match result {
                        Ok(_) => {
                            m.done.insert(item.path.clone(), tr!("✓ с Modrinth (похожий)").into());
                        }
                        Err(e) => {
                            let text = tr!("Не скачался {0}: {1}", item.name, format!("{:#}", e));
                            app.toast(&text, 3);
                        }
                    }
                    app.manual_refresh();
                });
            });
        });
    }

    fn manual_close(&mut self) {
        let Some(mut m) = self.manual.take() else { return };
        m.timer.stop();
        ui_of(self).set_mf_visible(false);
        let left = manual::still_missing(&m.items, &m.game_dir).len();
        if let Some(done) = m.on_close.take() {
            done(self, left);
        }
    }
}

pub fn connect(ui: &AppWindow) {
    ui.on_mf_page(|i| { with_app(|a| a.manual_page(i as usize)); });
    ui.on_mf_similar(|i| { with_app(|a| a.manual_similar(i as usize)); });
    ui.on_mf_open_all(|| { with_app(|a| a.manual_open_all()); });
    ui.on_mf_open_downloads(|| { with_app(|_| ops::open(&manual::downloads_folder().display().to_string())); });
    ui.on_mf_close(|| { with_app(|a| a.manual_close()); });
}
