//! Состояние окна и все действия. Живёт в потоке окна (thread_local), рабочие потоки
//! возвращают результаты через `slint::invoke_from_event_loop` → [`with_app`].

use mmu_core::tr;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use mmu_core::config::{self, Config, Profile};
use mmu_core::content::{self, Content};
use mmu_core::modrinth::Client;
use mmu_core::scan::{self, ScanOptions};
use mmu_core::transaction::{self, Transaction};
use mmu_core::view::{self, Category, Personal, Row, Sort};
use mmu_core::{detect, install, launch, ops, Loader, ModEntry};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};

use crate::icons;
use crate::{AppWindow, DetailsData, HistoryItem, ModRow, ProfileForm, ProfileItem, ToastData};

const LOADERS: [Loader; 4] = [Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge];
const CHANNEL_KEYS: [&str; 3] = ["release", "beta", "alpha"];
const PARALLEL: [i64; 6] = [1, 2, 3, 4, 6, 8];

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Доступ к состоянию из потока окна. Вложенные вызовы недопустимы — действия, которые
/// вызывают другие действия, откладываются через `defer`.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.borrow_mut().as_mut().map(f))
}

/// Выполнить позже в потоке окна (после текущего обработчика).
pub(crate) fn defer(f: impl FnOnce(&mut App) + 'static) {
    slint::Timer::single_shot(Duration::ZERO, move || {
        with_app(f);
    });
}

/// Из рабочего потока — в поток окна.
pub(crate) fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with_app(f);
    });
}

type Pending = Box<dyn FnOnce(&mut App)>;

pub struct App {
    pub(crate) ui: Weak<AppWindow>,
    pub(crate) config: Config,
    pub(crate) content: Content,
    /// Результаты проверки по (сборка, тип контента) — вкладки переключаются без новой проверки
    pub(crate) results: HashMap<(String, Content), Vec<ModEntry>>,
    pub(crate) checked_at: HashSet<(String, Content)>,
    pub(crate) entries: Vec<ModEntry>,
    pub(crate) rows: Rc<VecModel<ModRow>>,
    pub(crate) checked: HashSet<String>,
    pub(crate) selected: Option<String>,
    pub(crate) category: Category,
    pub(crate) sort: Sort,
    /// Вид «Дерево»: моды, у которых раскрытие переключено вручную (относительно настройки «сразу раскрывать»)
    pub(crate) tree_toggled: HashSet<String>,
    pub(crate) query: String,
    pub(crate) tag_keys: Vec<String>,
    pub(crate) tag: Option<String>,
    pub(crate) icons: HashMap<String, Image>,
    pub(crate) icons_requested: HashSet<String>,
    pub(crate) icon_jobs: Sender<icons::Job>,
    pub(crate) busy: bool,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) generation: u64,
    pub(crate) log: Rc<VecModel<SharedString>>,
    pub(crate) toasts: Rc<VecModel<ToastData>>,
    pub(crate) pending: Option<Pending>,
    pub(crate) pending_cancel: Option<Pending>,
    /// Третья кнопка подтверждения (между «Отмена» и главной)
    pub(crate) pending_alt: Option<Pending>,
    /// Сборки, найденные в лаунчерах (окно «Новая сборка»), и выбранная из них
    pub(crate) instances: Vec<mmu_core::launchers::Instance>,
    pub(crate) chosen_instance: Option<mmu_core::launchers::Instance>,
    pub(crate) editing: Option<String>,
    pub(crate) banner_closed: bool,
    pub(crate) history: Vec<transaction::Stored>,
    pub(crate) catalog: crate::catalog::CatalogState,
    pub(crate) modpacks: crate::modpacks::ModpackState,
    /// Кнопки уведомлений: ключ уведомления → что сделать по нажатию
    pub(crate) toast_actions: HashMap<i32, ToastAction>,
    pub(crate) toast_next: i32,
    /// Окно файлов «только с сайта»
    pub(crate) manual: Option<crate::manual::ManualState>,
    /// Перенос в другой лаунчер и строка сборки
    pub(crate) tools: crate::tools::ToolsState,
    pub(crate) app_update: crate::updates::UpdateState,
    pub(crate) game: crate::gameplay::GameState,
    pub(crate) launch: crate::launch_check::LaunchState,
    pub(crate) background: crate::background::BackgroundState,
    pub(crate) maint: crate::maintenance::MaintState,
    pub(crate) downloads: crate::downloads::DownloadsState,
    pub(crate) palette: crate::palette::PaletteState,
    pub(crate) onboarding: crate::onboarding::OnboardingState,
}

/// Что сделать по кнопке уведомления.
pub(crate) type ToastAction = Box<dyn FnOnce(&mut App)>;

pub(crate) fn ui_of(app: &App) -> AppWindow {
    app.ui.upgrade().expect(tr!("окно"))
}

impl App {
    pub(crate) fn personal(&self) -> Personal {
        let profile = self.config.profile();
        Personal {
            pinned: profile.pinned.keys().cloned().collect(),
            favorites: self.config.favorites.iter().cloned().collect(),
            notes: self.config.mod_notes.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            tags: self.config.mod_tags.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        }
    }

    pub(crate) fn save_config(&mut self) {
        if let Err(e) = self.config.save() {
            self.log(&tr!("Не удалось сохранить настройки: {0}", format!("{:#}", e)));
        }
    }

    pub fn log(&mut self, text: &str) {
        let line = format!("{}  {}", chrono::Local::now().format("%H:%M:%S"), text);
        self.log.push(line.as_str().into());
        let path = config::data_dir().join("logs").join(if config::is_alpha_build() { "alpha.log" } else { "rust.log" });
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {}", chrono::Local::now().format("%Y-%m-%d"), line);
        }
    }

    /// Уведомление в углу окна, само исчезает. tone: 1 — успех, 2 — предупреждение, 3 — ошибка.
    pub fn toast(&mut self, text: &str, tone: i32) {
        self.push_toast(text, tone, "", if tone == 3 { 8 } else { 4 }, None);
    }

    /// Уведомление с кнопкой («Отменить», «Обновить»): висит дольше, по нажатию — `action`.
    pub fn toast_with(&mut self, text: &str, tone: i32, label: &str, seconds: u64, action: impl FnOnce(&mut App) + 'static) {
        self.push_toast(text, tone, label, seconds, Some(Box::new(action)));
    }

    pub(crate) fn push_toast(&mut self, text: &str, tone: i32, label: &str, seconds: u64, action: Option<ToastAction>) {
        self.log(text);
        self.toast_next += 1;
        let key = self.toast_next;
        if let Some(action) = action {
            self.toast_actions.insert(key, action);
        }
        self.toasts.push(ToastData { text: text.into(), tone, action: label.into(), key });
        slint::Timer::single_shot(Duration::from_secs(seconds), move || {
            with_app(|app| app.drop_toast(key));
        });
    }

    fn drop_toast(&mut self, key: i32) {
        if let Some(row) = self.toasts.iter().position(|t| t.key == key) {
            self.toasts.remove(row);
        }
        self.toast_actions.remove(&key);
    }

    pub fn toast_clicked(&mut self, key: i32) {
        let action = self.toast_actions.remove(&key);
        self.drop_toast(key);
        if let Some(action) = action {
            action(self);
        }
    }

    fn game_dir(&self) -> PathBuf {
        self.config.profile().game_dir()
    }

    /// Папка текущего типа контента (у датапаков — в последнем сыгранном мире).
    pub(crate) fn content_dir_for(&self, content: Content) -> Option<PathBuf> {
        let game = self.game_dir();
        if self.config.profile().mods_path.is_empty() {
            return None;
        }
        let world = if content.per_world() { content::pick_world(&game, None) } else { None };
        content.path(&game, world.as_deref())
    }

    pub(crate) fn content_dir(&self) -> Option<PathBuf> {
        let game = self.game_dir();
        if self.config.profile().mods_path.is_empty() {
            return None;
        }
        let world = if self.content.per_world() { content::pick_world(&game, None) } else { None };
        self.content.path(&game, world.as_deref())
    }

    fn result_key(&self) -> (String, Content) {
        (self.config.current_profile.clone(), self.content)
    }

    // ------------------------------------------------------------------ Сборки

    pub(crate) fn refresh_profiles(&self) {
        let ui = ui_of(self);
        let items: Vec<ProfileItem> = self
            .config
            .profiles
            .iter()
            .map(|(name, p)| ProfileItem {
                name: name.as_str().into(),
                subtitle: format!("{} · {} · {}", p.game_version, loader_title(p.loader()), p.source_title()).into(),
                modpack: !p.mods_path.is_empty() && mmu_core::modpack::load_state(&p.game_dir()).is_some(),
            })
            .collect();
        let current = self.config.profiles.get_index_of(&self.config.current_profile).unwrap_or(0) as i32;
        ui.set_profiles(ModelRc::new(VecModel::from(items)));
        ui.set_current_profile(current);
    }

    /// Показывает текущую сборку: шапка, локальный список, при необходимости — проверка.
    pub fn open_profile(&mut self) {
        self.generation += 1;
        self.checked.clear();
        self.selected = None;
        self.banner_closed = false;
        let ui = ui_of(self);
        let profile = self.config.profile().clone();
        ui.set_profile_name(self.config.current_profile.as_str().into());
        ui.set_game_version(profile.game_version.as_str().into());
        ui.set_channel_index(CHANNEL_KEYS.iter().position(|c| *c == profile.channel).unwrap_or(1) as i32);
        ui.set_content_index(Content::ALL.iter().position(|c| *c == self.content).unwrap_or(0) as i32);
        ui.set_details_visible(false);
        self.refresh_profiles();
        self.loader_check_start();

        let dir = self.content_dir();
        ui.set_path(dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default().into());
        ui.set_has_folder(!profile.mods_path.is_empty() && profile.game_dir().is_dir());
        ui.set_can_rollback(dir.as_ref().map(|d| !transaction::list(d).is_empty()).unwrap_or(false));

        let key = self.result_key();
        if let Some(entries) = self.results.get(&key) {
            self.entries = entries.clone();
        } else {
            self.entries = match &dir {
                Some(d) => scan::index_content_with(d, self.content, mmu_core::cache::ScanCache::open_default().as_mut(), &|_| {})
                    .unwrap_or_default(),
                None => Vec::new(),
            };
        }
        self.update_empty_text();
        self.refresh_rows();
        if self.content == Content::Mods && !self.entries.is_empty() {
            self.malware_scan(false);
        }
        let auto = self.config.setting_bool("auto_check", true);
        if auto && !self.checked_at.contains(&key) && !self.entries.is_empty() {
            self.check();
        }
        if auto {
            self.modpack_auto_check();
        }
    }

    fn update_empty_text(&self) {
        let ui = ui_of(self);
        let profile = self.config.profile();
        let (title, text) = if profile.mods_path.is_empty() {
            (tr!("Сборка не настроена"), tr!("Укажите папку игры: кнопка с карандашом рядом с названием.").to_string())
        } else if !profile.game_dir().is_dir() {
            (tr!("Папка не найдена"), tr!("{0} — возможно, сборку удалили или перенесли.", profile.mods_path))
        } else if self.content.per_world() && self.content_dir().is_none() {
            (tr!("Нет миров"), tr!("Датапаки лежат в папке мира. Создайте мир в игре, и он появится здесь.").to_string())
        } else {
            (tr!("Здесь пока пусто"), tr!("В папке {0} нет файлов. Найти и поставить можно в «Каталоге».", self.content.folder()))
        };
        ui.set_empty_title(title.into());
        ui.set_empty_text(text.into());
    }

    pub fn choose_profile(&mut self, index: usize) {
        let Some(name) = self.config.profiles.get_index(index).map(|(n, _)| n.clone()) else { return };
        if name == self.config.current_profile && ui_of(self).get_page() == 0 {
            return;
        }
        if name != self.config.current_profile && self.auto_bisect_running() {
            self.toast(tr!("Идёт автоматический поиск проблемного мода — остановите его, чтобы сменить сборку."), 2);
            self.refresh_profiles();
            return;
        }
        self.config.current_profile = name;
        self.save_config();
        ui_of(self).set_page(0);
        self.open_profile();
    }

    // ------------------------------------------------------------------ Список

    pub fn refresh_rows(&mut self) {
        let ui = ui_of(self);
        let personal = self.personal();
        let group = self.config.setting_bool("group_by_status", true);
        let mode = self.view_mode();
        ui.set_view_index(view::ViewMode::ALL.iter().position(|m| *m == mode).unwrap_or(0) as i32);
        self.refresh_presets();
        self.refresh_readiness();
        let rows = view::build_view(&self.entries, &personal, self.category, &self.query, self.tag.as_deref(), self.sort, group, mode);
        let project_type = self.content.project_type();
        let expand_all = self.config.setting_bool("expand_dependencies", false);
        let parents: HashSet<usize> = rows.iter().filter_map(|r| if let Row::Child { parent, .. } = r { Some(*parent) } else { None }).collect();
        let mut out = Vec::with_capacity(rows.len());
        let mut wanted_icons = Vec::new();
        for row in rows {
            let (i, child) = match row {
                Row::Header { title, count } => {
                    out.push(ModRow { header: true, title: title.into(), count: count as i32, ..Default::default() });
                    continue;
                }
                Row::Mod(i) => (i, None),
                Row::Child { index, parent, kind, last } => (index, Some((parent, kind, last))),
            };
            let e = &self.entries[i];
            if let Some((parent, _, _)) = &child {
                let key = self.entries[*parent].row_key();
                if expand_all == self.tree_toggled.contains(&key) {
                    continue; // Мод свёрнут
                }
            }
            if let (Some(pid), Some(url)) = (&e.project_id, &e.icon_url) {
                if !self.icons.contains_key(pid) && !self.icons_requested.contains(pid) {
                    wanted_icons.push((pid.clone(), url.clone()));
                }
            }
            let mut row = self.row_of(e, &personal, project_type);
            match child {
                Some((_, kind, last)) => {
                    row.depth = 1;
                    row.last = last;
                    let what = view::dep_kind_title(&kind);
                    if !what.is_empty() {
                        row.subtitle = tr!("{0} зависимость · {1}", capitalize(what), row.subtitle).trim_end_matches(" · ").into();
                    }
                }
                None if mode == view::ViewMode::Tree && parents.contains(&i) => {
                    row.expandable = true;
                    row.expanded = expand_all != self.tree_toggled.contains(&e.row_key());
                }
                None => {}
            }
            out.push(row);
        }
        for (pid, url) in wanted_icons {
            self.icons_requested.insert(pid.clone());
            let _ = self.icon_jobs.send(icons::Job { project_id: pid, url });
        }
        self.rows.set_vec(out);

        let counts = view::category_counts(&self.entries, &personal);
        ui.set_counts(ModelRc::new(VecModel::from(counts.iter().map(|c| *c as i32).collect::<Vec<_>>())));
        ui.set_category(Category::ALL.iter().position(|c| *c == self.category).unwrap_or(0) as i32);
        let updates = self.entries.iter().filter(|e| view::is_updatable(e, &personal)).count();
        ui.set_updates_count(updates as i32);
        ui.set_checked_count(self.checked.len() as i32);
        ui.set_all_checked(!self.entries.is_empty() && self.checked.len() == self.entries.len());

        let total: u64 = self.entries.iter().map(|e| e.size).sum();
        let files = self.entries.iter().filter(|e| e.has_file()).count();
        ui.set_files_info(tr!("{0} файлов · {1}", files, view::format_size(total)).into());

        let tags = view::collect_tags(&self.entries, &personal);
        self.tag_keys = tags.iter().map(|(k, _, _)| k.clone()).collect();
        let mut titles: Vec<SharedString> = vec![tr!("Все метки").into()];
        titles.extend(tags.iter().map(|(_, t, n)| SharedString::from(format!("{t} ({n})"))));
        ui.set_tags(ModelRc::new(VecModel::from(titles)));
        let tag_index = self.tag.as_ref().and_then(|t| self.tag_keys.iter().position(|k| k == t)).map(|i| i + 1).unwrap_or(0);
        ui.set_tag_index(tag_index as i32);

        let problems = self.entries.iter().filter(|e| view::is_problem(e)).count();
        let missing = self.entries.iter().filter(|e| e.status == mmu_core::Status::Required).count();
        let banner = if missing > 0 && !self.banner_closed && self.content == Content::Mods {
            tr!("Проблемы в сборке: {0}. Не хватает обязательных зависимостей: {1} — без них игра не запустится. \
                 Поставьте их кнопкой ↓ в строке «Не установлен» (раздел «К установке»).", problems, missing)
        } else if problems > 0 && !self.banner_closed && self.content == Content::Mods {
            tr!("Проблемы в сборке: {0}. Моды «Не для этой версии» сделаны для другой игры или загрузчика — \
                 игра может не запуститься. Программа предложит обновление, когда подходящая версия выйдет.", problems)
        } else {
            String::new()
        };
        ui.set_banner(banner.into());
        self.refresh_bisect_banner();
        self.refresh_details();
        if ui.get_page() == 3 {
            self.refresh_stats();
        }
    }

    fn row_of(&self, e: &ModEntry, p: &Personal, project_type: &str) -> ModRow {
        let (status, tone) = view::status_label(e, p);
        let (subtitle, sub_tone) = view::subtitle(e);
        let note = p.note(e);
        let subtitle = if !note.is_empty() && sub_tone.is_none() { format!("📝 {note}") } else { subtitle };
        let icon = e.project_id.as_ref().and_then(|pid| self.icons.get(pid)).cloned();
        let new_version = if view::is_updatable(e, p) {
            e.new_version().unwrap_or_default()
        } else if e.can_install() {
            e.latest.as_ref().map(|v| v.version_number.as_str()).unwrap_or_default()
        } else {
            ""
        };
        ModRow {
            header: false,
            key: e.row_key().into(),
            name: e.name.as_str().into(),
            subtitle: subtitle.into(),
            sub_tone: sub_tone.map(|t| t.index()).unwrap_or(0),
            has_sub_tone: sub_tone.is_some(),
            version: e.current_version().into(),
            new_version: new_version.into(),
            size: if e.has_file() {
                view::format_size(e.size).into()
            } else {
                e.latest.as_ref().and_then(|v| v.primary_file()).map(|f| view::format_size(f.size)).unwrap_or_default().into()
            },
            date: view::format_date(&e.date).into(),
            status: status.into(),
            tone: tone.index(),
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
            letter: e.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
            disabled: e.disabled,
            favorite: p.is_favorite(e),
            pinned: p.is_pinned(e),
            checked: self.checked.contains(&e.row_key()),
            can_update: view::is_updatable(e, p) || e.can_install(),
            has_file: e.has_file(),
            manual: e.manual_url().is_some(),
            selected: self.selected.as_deref() == Some(e.row_key().as_str()),
            has_page: e.page_url(project_type).is_some(),
            can_link_github: (self.content == Content::Mods && e.has_file() && e.status == mmu_core::Status::NotFound) || e.source() == "GitHub",
            github: e.source() == "GitHub",
            ..Default::default()
        }
    }

    /// Иконка готова: подставить во все строки этого проекта.
    pub fn icon_ready(&mut self, project_id: String, image: Option<Image>) {
        let Some(image) = image else { return };
        self.icons.insert(project_id.clone(), image.clone());
        self.catalog_icon_ready(&project_id, &image);
        let files: HashSet<String> = self
            .entries
            .iter()
            .filter(|e| e.project_id.as_deref() == Some(project_id.as_str()))
            .map(|e| e.row_key())
            .collect();
        for i in 0..self.rows.row_count() {
            let mut row = self.rows.row_data(i).unwrap();
            if !row.header && files.contains(row.key.as_str()) {
                row.icon = image.clone();
                row.has_icon = true;
                self.rows.set_row_data(i, row);
            }
        }
        if self.selected.as_deref().map(|s| files.contains(s)).unwrap_or(false) {
            self.refresh_details();
        }
    }

    fn entry(&self, file: &str) -> Option<&ModEntry> {
        self.entries.iter().find(|e| e.row_key() == file)
    }

    fn refresh_details(&self) {
        let ui = ui_of(self);
        let Some(e) = self.selected.as_deref().and_then(|f| self.entry(f)) else {
            ui.set_details_visible(false);
            return;
        };
        let p = self.personal();
        let (status, tone) = view::status_label(e, &p);
        let icon = e.project_id.as_ref().and_then(|pid| self.icons.get(pid)).cloned();
        let tags: Vec<String> = view::entry_tags(e, &p).into_iter().map(|(_, t)| t).collect();
        let issues = view::entry_issues(e);
        let reason = (!issues.is_empty()).then(|| {
            let text = issues.join(", ");
            let mut chars = text.chars();
            chars.next().map(|c| c.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
        });
        let install_version = e.latest.as_ref().filter(|_| e.can_install()).map(|v| v.version_number.clone()).unwrap_or_default();
        ui.set_details(DetailsData {
            key: e.row_key().into(),
            name: e.name.as_str().into(),
            file_name: e.file_name.as_str().into(),
            status: status.into(),
            tone: tone.index(),
            description: e.description.as_str().into(),
            reason: reason.unwrap_or_default().into(),
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
            letter: e.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
            version: e.current_version().into(),
            new_version: if view::is_updatable(e, &p) {
                e.new_version().unwrap_or_default().into()
            } else {
                install_version.as_str().into()
            },
            size: view::format_size(e.size).into(),
            date: view::format_date(&e.date).into(),
            side: e.side().unwrap_or_default().into(),
            tags: tags.join(" · ").into(),
            has_page: e.page_url(self.content.project_type()).is_some(),
            disabled: e.disabled,
            pinned: p.is_pinned(e),
            favorite: p.is_favorite(e),
            note: p.note(e).into(),
            can_update: view::is_updatable(e, &p) || e.can_install(),
            has_file: e.has_file(),
            manual: e.manual_url().is_some(),
            manual_version: e.new_version().filter(|_| e.manual_url().is_some()).unwrap_or_default().into(),
            source: e.source().into(),
            required_by: e.required_by.join(", ").into(),
        });
        ui.set_details_visible(true);
    }

    pub fn row_clicked(&mut self, file: &str) {
        if !self.config.setting_bool("details_on_select", true) {
            self.selected = if self.selected.as_deref() == Some(file) { None } else { Some(file.to_string()) };
        } else {
            self.selected = Some(file.to_string());
        }
        self.refresh_rows();
    }

    pub fn row_toggled(&mut self, file: &str, on: bool) {
        if on {
            self.checked.insert(file.to_string());
        } else {
            self.checked.remove(file);
        }
        let ui = ui_of(self);
        ui.set_checked_count(self.checked.len() as i32);
        ui.set_all_checked(!self.entries.is_empty() && self.checked.len() == self.entries.len());
    }

    pub fn check_all(&mut self, on: bool) {
        self.checked = if on { self.entries.iter().map(|e| e.row_key()).collect() } else { HashSet::new() };
        self.refresh_rows();
    }

    pub fn set_category(&mut self, index: usize) {
        self.category = Category::ALL.get(index).copied().unwrap_or_default();
        self.refresh_rows();
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.refresh_rows();
    }

    pub fn set_tag(&mut self, index: usize) {
        self.tag = if index == 0 { None } else { self.tag_keys.get(index - 1).cloned() };
        self.refresh_rows();
    }

    pub fn view_mode(&self) -> view::ViewMode {
        view::ViewMode::from_key(self.config.settings.get("view_mode").and_then(|v| v.as_str()).unwrap_or("flat"))
    }

    pub fn set_view(&mut self, index: usize) {
        let mode = view::ViewMode::ALL.get(index).copied().unwrap_or_default();
        self.config.set_setting("view_mode", mode.key());
        self.save_config();
        self.refresh_rows();
    }

    pub fn row_expand(&mut self, key: &str) {
        if !self.tree_toggled.remove(key) {
            self.tree_toggled.insert(key.to_string());
        }
        self.refresh_rows();
    }

    pub fn set_sort(&mut self, index: usize) {
        self.sort = Sort::ALL.get(index).copied().unwrap_or_default();
        self.refresh_rows();
    }

    pub fn set_content(&mut self, index: usize) {
        let content = Content::ALL.get(index).copied().unwrap_or_default();
        if content == self.content {
            return;
        }
        self.store_results();
        self.content = content;
        self.category = Category::All;
        self.tag = None;
        self.open_profile();
    }

    pub(crate) fn store_results(&mut self) {
        let key = self.result_key();
        if self.checked_at.contains(&key) {
            self.results.insert(key, self.entries.clone());
        }
    }

    pub fn set_channel(&mut self, index: usize) {
        let key = CHANNEL_KEYS[index.min(2)];
        if self.config.profile().channel == key {
            return;
        }
        self.config.profile_mut().channel = key.to_string();
        self.save_config();
        ui_of(self).set_channel_index(index as i32);
        self.forget_results();
        self.check();
    }

    pub(crate) fn forget_results(&mut self) {
        let name = self.config.current_profile.clone();
        self.results.retain(|(p, _), _| *p != name);
        self.checked_at.retain(|(p, _)| *p != name);
    }

    // ------------------------------------------------------------------ Фоновые операции

    fn set_busy(&mut self, busy: bool, text: &str) {
        self.busy = busy;
        let ui = ui_of(self);
        ui.set_busy(busy);
        ui.set_status_text(text.into());
        ui.set_progress(-1.0);
    }

    pub fn check(&mut self) {
        if self.busy {
            return;
        }
        let Some(dir) = self.content_dir() else { return };
        if !dir.exists() && self.content == Content::Mods {
            self.toast(&tr!("Папка не найдена: {0}", dir.display()), 3);
            return;
        }
        let profile = self.config.profile().clone();
        let options = ScanOptions {
            game_version: profile.game_version.clone(),
            loader: profile.loader(),
            channel: profile.channel(),
            content: self.content,
        };
        self.generation += 1;
        let generation = self.generation;
        let key = self.result_key();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.set_busy(true, tr!("Проверка…"));
        self.log(&tr!("Проверка «{0}» ({1}): {2}", key.0, self.content.title(), dir.display()));
        std::thread::spawn(move || {
            let progress = |text: &str| {
                let text = text.to_string();
                post(move |app| {
                    if app.generation == generation {
                        ui_of(app).set_status_text(text.into());
                    }
                });
            };
            let result = scan::scan(&dir, &options, &Client::default(), &progress);
            post(move |app| app.scan_done(generation, key, result));
        });
    }

    fn scan_done(&mut self, generation: u64, key: (String, Content), result: anyhow::Result<scan::ScanReport>) {
        if generation != self.generation {
            return; // Пока шла проверка, открыли другую сборку
        }
        self.set_busy(false, "");
        match result {
            Ok(report) => {
                for w in &report.warnings {
                    self.toast(w, 2);
                }
                let updates = report.updates().count();
                self.log(&tr!("Проверено: {0} файлов, обновлений {1}", report.entries.len(), updates));
                self.entries = report.entries;
                let mods = key.1 == Content::Mods;
                if mods {
                    self.mark_new_updates();
                }
                self.checked_at.insert(key.clone());
                self.results.insert(key, self.entries.clone());
                self.checked.retain(|f| self.entries.iter().any(|e| &e.row_key() == f));
                self.refresh_rows();
                if mods {
                    self.check_loader_requirements();
                    self.tell_unused();
                    self.readiness_check();
                }
            }
            Err(e) => self.toast(&tr!("Проверка не удалась: {0}", format!("{:#}", e)), 3),
        }
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.set_busy(false, "");
        self.toast(tr!("Отменено"), 0);
    }

    /// Обновляет перечисленные файлы (по имени). Пустой список — все доступные обновления.
    pub fn update(&mut self, files: Vec<String>) {
        if self.busy {
            return;
        }
        let personal = self.personal();
        let picked: Vec<ModEntry> = self
            .entries
            .iter()
            .filter(|e| {
                let wanted = files.is_empty() || files.contains(&e.row_key());
                wanted && (view::is_updatable(e, &personal) || (!files.is_empty() && e.can_install()))
            })
            .cloned()
            .collect();
        if picked.is_empty() {
            self.toast(tr!("Обновлять нечего"), 0);
            return;
        }
        let snapshot = picked.len() > 1; // Снимок перед массовым обновлением — к нему можно вернуться
        self.run_update(picked, "update", snapshot);
    }

    /// Ставит `latest` каждой записи одной операцией `kind` (её можно откатить на странице «История»).
    pub(crate) fn run_update(&mut self, picked: Vec<ModEntry>, kind: &'static str, snapshot: bool) {
        let locked = install::locked_files(&picked);
        if !locked.is_empty() {
            self.toast(&tr!("Файлы заняты — закройте игру: {0}", locked.join(", ")), 3);
            return;
        }
        let Some(dir) = self.content_dir() else { return };
        if snapshot {
            self.auto_snapshot("update_all");
        }
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.generation += 1;
        let generation = self.generation;
        self.set_busy(true, &tr!("Обновление: 0 из {0}", picked.len()));
        self.log(&tr!("Обновление {0} файлов в {1}", picked.len(), dir.display()));
        let title = if kind == "migrate" { tr!("Переход «{0}»", self.config.current_profile) } else { tr!("Обновление «{0}»", self.config.current_profile) };
        let dl = self.track(&title, "mods", cancel.clone());
        std::thread::spawn(move || {
            let client = Client::default();
            let refs: Vec<&ModEntry> = picked.iter().collect();
            let mut tx = Transaction::new(&dir, kind);
            let outcomes = mmu_core::downloads::with_job(Some(dl.clone()), || install::update_all(
                client.agent(),
                &refs,
                &dir,
                &mut tx,
                &move |done, total, name| {
                    let text = tr!("Обновление: {0} из {1} — {2}", done, total, name);
                    let progress = done as f32 / total.max(1) as f32;
                    post(move |app| {
                        if app.generation == generation {
                            let ui = ui_of(app);
                            ui.set_status_text(text.into());
                            ui.set_progress(progress);
                        }
                    });
                },
                &cancel,
            ));
            crate::downloads::finish_outcomes(&dl, &outcomes, cancel.load(Ordering::Relaxed));
            let report: Vec<(String, install::Outcome)> =
                picked.iter().map(|e| e.name.clone()).zip(outcomes).collect();
            post(move |app| app.update_done(report));
        });
    }

    fn update_done(&mut self, report: Vec<(String, install::Outcome)>) {
        self.set_busy(false, "");
        let ok = report.iter().filter(|(_, o)| o.is_ok()).count();
        for (name, outcome) in &report {
            match outcome {
                install::Outcome::Updated { from, to } => self.log(&format!("✔ {name}: {from} → {to}")),
                other => self.log(&format!("✘ {name}: {other:?}")),
            }
        }
        let failed: Vec<&str> = report.iter().filter(|(_, o)| !o.is_ok()).map(|(n, _)| n.as_str()).collect();
        if failed.is_empty() {
            self.toast(&tr!("Обновлено: {0}", ok), 1);
        } else {
            self.toast(&tr!("Обновлено: {0}, не удалось: {1}", ok, failed.join(", ")), 3);
        }
        if ok > 0 {
            if let Some(dir) = self.content_dir() {
                self.push_undo_transaction(tr!("обновление"), dir);
            }
        }
        self.checked.clear();
        self.forget_results();
        self.prune_backups(false);
        self.check();
    }

    // ------------------------------------------------------------------ Действия с модом

    pub fn row_action(&mut self, file: &str, action: &str) {
        let Some(e) = self.entry(file).cloned() else { return };
        match action {
            "update" => self.update(vec![file.to_string()]),
            "page" => {
                if let Some(url) = e.page_url(self.content.project_type()) {
                    ops::open(&url);
                }
            }
            "folder" if e.has_file() => ops::show_in_explorer(&e.path),
            "manual" => {
                if let Some(url) = e.manual_url() {
                    ops::open(url);
                    self.toast(tr!("Скачайте файл на странице и положите его в папку модов — программа увидит его при следующей проверке"), 0);
                }
            }
            "folder" | "pin" | "disable" | "delete" if !e.has_file() => {}
            "favorite" => {
                let before = self.config.favorites.clone();
                self.push_undo(tr!("избранное"), move |app| {
                    app.config.favorites = before;
                    app.save_config();
                    app.refresh_rows();
                });
                let key = e.key();
                if let Some(pos) = self.config.favorites.iter().position(|k| *k == key) {
                    self.config.favorites.remove(pos);
                } else {
                    self.config.favorites.push(key);
                }
                self.save_config();
                self.refresh_rows();
            }
            "pin" => {
                let before = self.config.profile().pinned.clone();
                self.push_undo(tr!("закрепление"), move |app| {
                    app.config.profile_mut().pinned = before;
                    app.save_config();
                    app.refresh_rows();
                });
                let key = e.key();
                let pinned = &mut self.config.profile_mut().pinned;
                if pinned.shift_remove(&key).is_none() {
                    pinned.insert(key, e.current_version().to_string());
                    self.toast(&tr!("«{0}» закреплён на версии {1}", e.name, e.current_version()), 1);
                }
                self.save_config();
                self.refresh_rows();
            }
            "disable" => self.toggle_disabled(&[e]),
            "delete" => self.confirm_delete(vec![e]),
            "github-link" => self.github_link_open(&e),
            "github-unlink" => self.github_unlink(&e),
            _ => {}
        }
    }

    pub(crate) fn toggle_disabled(&mut self, picked: &[ModEntry]) {
        let disable = picked.iter().any(|e| !e.disabled);
        let errors = self.rename_disabled(picked, disable);
        self.store_results();
        let changed: Vec<ModEntry> = self
            .entries
            .iter()
            .filter(|e| e.disabled == disable && picked.iter().any(|p| p.key() == e.key()))
            .cloned()
            .collect();
        if !changed.is_empty() {
            self.push_undo(if disable { tr!("выключение") } else { tr!("включение") }, move |app| {
                let errors = app.rename_disabled(&changed, !disable);
                app.store_results();
                app.refresh_rows();
                if !errors.is_empty() {
                    app.toast(&errors.join("\n"), 3);
                }
            });
        }
        if errors.is_empty() {
            let what = if picked.len() == 1 { format!("«{}»", picked[0].name) } else { tr!("Модов: {0}", picked.len()) };
            self.toast(&format!("{what} {}", if disable { tr!("выключен(ы)") } else { tr!("включен(ы)") }), 1);
        } else {
            self.toast(&errors.join("\n"), 3);
        }
        self.refresh_rows();
    }

    /// Выключает или включает файлы и обновляет записи списка. Возвращает ошибки.
    pub(crate) fn rename_disabled(&mut self, picked: &[ModEntry], disable: bool) -> Vec<String> {
        let mut errors = Vec::new();
        for e in picked {
            match ops::set_disabled(&e.path, disable) {
                Ok(new_path) => {
                    if let Some(entry) = self.entries.iter_mut().find(|x| x.file_name == e.file_name) {
                        let old = entry.file_name.clone();
                        entry.file_name = new_path.file_name().unwrap().to_string_lossy().into_owned();
                        entry.path = new_path;
                        entry.disabled = disable;
                        if self.selected.as_deref() == Some(old.as_str()) {
                            self.selected = Some(entry.file_name.clone());
                        }
                        if self.checked.remove(&old) {
                            self.checked.insert(entry.file_name.clone());
                        }
                    }
                }
                Err(err) => errors.push(format!("{}: {err:#}", e.name)),
            }
        }
        errors
    }

    fn confirm_delete(&mut self, picked: Vec<ModEntry>) {
        if picked.is_empty() {
            return;
        }
        let title = if picked.len() == 1 { tr!("Удалить «{0}»?", picked[0].name) } else { tr!("Удалить модов: {0}?", picked.len()) };
        let text = tr!("Файлы переносятся в бэкап — удаление можно откатить в «Истории».");
        self.confirm(&title, text, tr!("Удалить"), true, move |app| {
            let Some(dir) = app.content_dir() else { return };
            let paths: Vec<PathBuf> = picked.iter().map(|e| e.path.clone()).collect();
            let (removed, errors) = ops::remove(&dir, &paths);
            app.entries.retain(|e| !removed.contains(&e.file_name));
            for f in &removed {
                app.checked.remove(f);
            }
            if app.selected.as_ref().map(|s| removed.contains(s)).unwrap_or(false) {
                app.selected = None;
            }
            app.store_results();
            ui_of(app).set_can_rollback(true);
            if !removed.is_empty() {
                app.push_undo_transaction(tr!("удаление"), dir.clone());
            }
            if errors.is_empty() {
                app.toast(&tr!("Удалено: {0}", removed.len()), 1);
            } else {
                app.toast(&tr!("Удалено: {0}. Ошибки: {1}", removed.len(), errors.join("; ")), 3);
            }
            app.refresh_rows();
        });
    }

    pub fn bulk(&mut self, action: &str) {
        let picked: Vec<ModEntry> = self.entries.iter().filter(|e| self.checked.contains(&e.row_key())).cloned().collect();
        let files: Vec<ModEntry> = picked.iter().filter(|e| e.has_file()).cloned().collect();
        match action {
            "update" => self.update(picked.iter().map(|e| e.row_key()).collect()),
            "disable" => self.toggle_disabled(&files),
            "delete" => self.confirm_delete(files),
            _ => {
                self.checked.clear();
                self.refresh_rows();
            }
        }
    }

    pub fn note_edited(&mut self, text: &str) {
        let Some(e) = self.selected.as_deref().and_then(|f| self.entry(f)) else { return };
        let key = e.key();
        if text.trim().is_empty() {
            self.config.mod_notes.shift_remove(&key);
        } else {
            self.config.mod_notes.insert(key, text.to_string());
        }
        self.save_config();
        // Список обновляется без пересборки панели, чтобы не сбить курсор в заметке
        let personal = self.personal();
        let project_type = self.content.project_type();
        for i in 0..self.rows.row_count() {
            let row = self.rows.row_data(i).unwrap();
            if !row.header && Some(row.key.as_str()) == self.selected.as_deref() {
                if let Some(e) = self.entry(row.key.as_str()) {
                    let mut new_row = self.row_of(e, &personal, project_type);
                    new_row.icon = row.icon.clone();
                    new_row.has_icon = row.has_icon;
                    self.rows.set_row_data(i, new_row);
                }
            }
        }
    }

    // ------------------------------------------------------------------ Откат и история

    pub fn rollback_last(&mut self) {
        let Some(dir) = self.content_dir() else { return };
        let Some(last) = transaction::list(&dir).into_iter().next() else {
            self.toast(tr!("Откатывать нечего"), 0);
            return;
        };
        self.confirm_rollback(dir, last);
    }

    pub(crate) fn confirm_rollback(&mut self, dir: PathBuf, stored: transaction::Stored) {
        let text = tr!("{0} от {1}. Поставленные файлы ({2}) удалятся, старые ({3}) вернутся на место.", kind_title(&stored.manifest.kind), stored.manifest.created.replace('T', " "), stored.manifest.installed.len(), stored.manifest.backed_up.len());
        self.confirm(tr!("Откатить изменение?"), &text, tr!("Откатить"), false, move |app| {
            let errors = transaction::rollback(&dir, &stored);
            if errors.is_empty() {
                app.toast(tr!("Откат выполнен"), 1);
            } else {
                app.toast(&tr!("Откат с ошибками: {0}", errors.join("; ")), 3);
            }
            app.forget_results();
            app.refresh_history();
            app.open_profile();
            app.check();
        });
    }

    pub fn refresh_history(&mut self) {
        let Some(dir) = self.content_dir() else {
            self.history.clear();
            ui_of(self).set_history(ModelRc::default());
            return;
        };
        self.history = transaction::list(&dir);
        let items: Vec<HistoryItem> = self
            .history
            .iter()
            .map(|s| HistoryItem {
                title: format!("{} — {}", kind_title(&s.manifest.kind), s.manifest.created.replace('T', " ")).into(),
                subtitle: describe(&s.manifest).into(),
                details: SharedString::new(),
            })
            .collect();
        ui_of(self).set_history(ModelRc::new(VecModel::from(items)));
        self.refresh_snapshots();
    }

    pub fn history_rollback(&mut self, index: usize) {
        let (Some(dir), Some(stored)) = (self.content_dir(), self.history.get(index).cloned()) else { return };
        self.confirm_rollback(dir, stored);
    }

    // ------------------------------------------------------------------ Подтверждение

    pub(crate) fn confirm(&mut self, title: &str, text: &str, ok: &str, danger: bool, action: impl FnOnce(&mut App) + 'static) {
        self.pending_cancel = None;
        self.pending_alt = None;
        self.pending = Some(Box::new(action));
        let ui = ui_of(self);
        ui.set_confirm_alt(SharedString::new());
        ui.set_confirm_title(title.into());
        ui.set_confirm_text(text.into());
        ui.set_confirm_ok(ok.into());
        ui.set_confirm_danger(danger);
        ui.set_confirm_visible(true);
    }

    /// Подтверждение с действием на «Отмену».
    pub(crate) fn confirm_or(
        &mut self,
        title: &str,
        text: &str,
        ok: &str,
        action: impl FnOnce(&mut App) + 'static,
        on_cancel: impl FnOnce(&mut App) + 'static,
    ) {
        self.confirm(title, text, ok, false, action);
        self.pending_cancel = Some(Box::new(on_cancel));
    }

    /// Подтверждение с третьей кнопкой: «Отмена», alt и главная ok.
    pub(crate) fn confirm3(
        &mut self,
        title: &str,
        text: &str,
        ok: &str,
        alt: &str,
        action: impl FnOnce(&mut App) + 'static,
        on_alt: impl FnOnce(&mut App) + 'static,
    ) {
        self.confirm(title, text, ok, false, action);
        self.pending_alt = Some(Box::new(on_alt));
        ui_of(self).set_confirm_alt(alt.into());
    }

    pub fn confirm_alt_answer(&mut self) {
        ui_of(self).set_confirm_visible(false);
        self.pending = None;
        self.pending_cancel = None;
        if let Some(on_alt) = self.pending_alt.take() {
            defer(on_alt);
        }
    }

    pub fn confirm_answer(&mut self, ok: bool) {
        ui_of(self).set_confirm_visible(false);
        self.pending_alt = None;
        let action = self.pending.take();
        let on_cancel = self.pending_cancel.take();
        match (ok, action, on_cancel) {
            (true, Some(action), _) => defer(action),
            (false, _, Some(on_cancel)) => defer(on_cancel),
            _ => {}
        }
    }

    // ------------------------------------------------------------------ Диалог сборки

    pub fn open_profile_dialog(&mut self, edit: Option<String>) {
        self.instances = mmu_core::launchers::discover_instances();
        self.chosen_instance = None;
        let ui = ui_of(self);
        let names: Vec<SharedString> = self
            .instances
            .iter()
            .map(|i| format!("{} — {}", i.name, mmu_core::launchers::source_title(&i.source)).into())
            .collect();
        ui.set_instances(ModelRc::new(VecModel::from(names)));
        let form = match &edit {
            Some(name) => form_of(name, &self.config.profiles[name]),
            None => ProfileForm {
                name: SharedString::new(),
                path: SharedString::new(),
                game_version: "1.21.11".into(),
                loader_index: 0,
                channel_index: 1,
                source: "manual".into(),
            },
        };
        ui.set_profile_editing(edit.is_some());
        self.editing = edit;
        ui.set_profile_error(SharedString::new());
        self.show_form(form);
    }

    /// Показывает форму заново: поля диалога связаны со значениями только при создании.
    fn show_form(&self, form: ProfileForm) {
        let ui = ui_of(self);
        ui.set_profile_dialog(false);
        ui.set_profile_form(form);
        ui.set_profile_dialog(true);
    }

    pub fn profile_instance(&mut self, index: usize) {
        let Some(instance) = self.instances.get(index).cloned() else { return };
        let mut form = ui_of(self).get_profile_form();
        form.name = instance.name.as_str().into();
        form.source = instance.source.as_str().into();
        self.fill_detected(&mut form, &instance.game_dir);
        form.path = instance.game_dir.display().to_string().into();
        // Версии из метаданных лаунчера точнее автоопределения по папке versions
        if let Some(game) = &instance.game_version {
            form.game_version = game.as_str().into();
        }
        if let Some(loader) = instance.loader.as_deref().and_then(|l| LOADERS.iter().position(|x| x.as_str() == l)) {
            form.loader_index = loader as i32;
        }
        self.chosen_instance = Some(instance);
        self.show_form(form);
    }

    fn fill_detected(&self, form: &mut ProfileForm, path: &Path) {
        let found = detect::detect(path);
        let game_dir = found.mods_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| path.to_path_buf());
        form.path = game_dir.display().to_string().into();
        if let Some(v) = found.game_version {
            form.game_version = v.into();
        }
        if let Some(l) = found.loader {
            form.loader_index = LOADERS.iter().position(|x| *x == l).unwrap_or(0) as i32;
        }
        if form.source == "manual" && game_dir.parent().map(|p| p.join("mmc-pack.json").is_file()).unwrap_or(false) {
            form.source = "prism".into();
        }
        if form.name.is_empty() {
            let inst = launch::instance_dir(&game_dir);
            form.name = inst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into();
        }
    }

    pub fn profile_browse(&mut self) {
        let mut form = ui_of(self).get_profile_form();
        let Some(folder) = rfd::FileDialog::new().set_title(tr!("Папка игры или экземпляра")).pick_folder() else { return };
        self.fill_detected(&mut form, &folder);
        self.show_form(form);
    }

    pub fn profile_detect(&mut self) {
        let mut form = ui_of(self).get_profile_form();
        let path = PathBuf::from(form.path.as_str());
        if !path.is_dir() {
            ui_of(self).set_profile_error(tr!("Папка не найдена").into());
            return;
        }
        self.fill_detected(&mut form, &path);
        ui_of(self).set_profile_error(SharedString::new());
        self.show_form(form);
    }

    pub fn profile_save(&mut self, form: ProfileForm) {
        let ui = ui_of(self);
        let name = form.name.trim().to_string();
        if name.is_empty() {
            ui.set_profile_error(tr!("Введите название").into());
            return;
        }
        if form.game_version.trim().is_empty() {
            ui.set_profile_error(tr!("Укажите версию игры").into());
            return;
        }
        let taken = self.config.profiles.contains_key(&name) && self.editing.as_deref() != Some(name.as_str());
        if taken {
            ui.set_profile_error(tr!("Сборка с таким названием уже есть").into());
            return;
        }
        let mut profile = self.editing.as_ref().and_then(|n| self.config.profiles.get(n).cloned()).unwrap_or_default();
        profile.mods_path = form.path.trim().to_string();
        profile.game_version = form.game_version.trim().to_string();
        profile.loader = LOADERS[form.loader_index.clamp(0, 3) as usize].as_str().to_string();
        profile.channel = CHANNEL_KEYS[form.channel_index.clamp(0, 2) as usize].to_string();
        profile.source = form.source.to_string();
        let chosen = self.chosen_instance.take().filter(|i| i.game_dir == Path::new(profile.mods_path.as_str()));
        if let Some(instance) = chosen {
            let found = instance.to_profile(&profile.channel);
            profile.loader_version = found.loader_version;
            profile.manual_mode = found.manual_mode && found.game_version == profile.game_version && found.loader == profile.loader;
            if let Some(id) = found.extra.get("launcher_id") {
                profile.extra.insert("launcher_id".into(), id.clone());
            }
        }
        match self.editing.take() {
            Some(old) => {
                let index = self.config.profiles.get_index_of(&old).unwrap_or(0);
                self.config.profiles.shift_remove(&old);
                self.config.profiles.shift_insert(index, name.clone(), profile);
                // Сборка «Default» без папки — заглушка Python-версии, её убираем, когда появилась настоящая
            }
            None => {
                self.drop_placeholder();
                self.config.profiles.insert(name.clone(), profile);
            }
        }
        self.config.current_profile = name;
        self.save_config();
        ui.set_profile_dialog(false);
        self.forget_results();
        ui.set_page(0);
        self.open_profile();
    }

    pub(crate) fn drop_placeholder(&mut self) {
        let empty = self.config.profiles.get("Default").map(|p| p.mods_path.is_empty()).unwrap_or(false);
        if empty && self.config.profiles.len() == 1 {
            self.config.profiles.shift_remove("Default");
        }
    }

    pub fn profile_remove(&mut self, name: Option<String>) {
        let Some(name) = name.or_else(|| self.editing.clone()) else { return };
        let text = tr!("Файлы сборки на диске не трогаются — она просто пропадёт из списка.");
        self.confirm(&tr!("Убрать «{0}» из списка?", name), text, tr!("Убрать"), true, move |app| {
            app.config.profiles.shift_remove(&name);
            app.config.normalize();
            app.save_config();
            ui_of(app).set_profile_dialog(false);
            app.editing = None;
            app.open_profile();
        });
    }

    pub fn profile_menu(&mut self, index: usize, action: &str) {
        let Some((name, profile)) = self.config.profiles.get_index(index).map(|(n, p)| (n.clone(), p.clone())) else { return };
        match action {
            "edit" => self.open_profile_dialog(Some(name)),
            "folder" => ops::open(&profile.mods_path),
            "play" if name == self.config.current_profile => self.play(),
            "play" => self.play_profile(&profile),
            "remove" => self.profile_remove(Some(name)),
            "modpack-update" => self.modpack_update_open(&name),
            "modpack-check" => self.modpack_repair_open(&name),
            "modpack-server" => self.modpack_server(&name),
            "transfer" => self.transfer_open(&name),
            "delete-files" => self.delete_files(&name),
            "clone" => self.clone_open(&name),
            "compare" => {
                let current = self.config.current_profile.clone();
                self.compare_profiles(&current, &name);
            }
            "options" => self.options_open(&name),
            _ => {}
        }
    }

    pub(crate) fn play_profile(&mut self, profile: &Profile) {
        match launch::launch(profile) {
            Ok(text) => {
                self.toast(&text, 1);
                self.game_launched();
            }
            Err(e) => self.toast(&format!("{e:#}"), 3),
        }
    }

    pub fn open_folder(&mut self) {
        if let Some(dir) = self.content_dir().filter(|d| d.exists()) {
            ops::open(&dir.display().to_string());
        } else {
            ops::open(&self.config.profile().mods_path);
        }
    }

    pub fn reread(&mut self) {
        let key = self.result_key();
        self.results.remove(&key);
        self.checked_at.remove(&key);
        self.open_profile();
    }

    // ------------------------------------------------------------------ Настройки

    pub fn apply_theme(&self) {
        let dark = match self.config.theme.as_str() {
            "light" => false,
            "dark" | "oled" | "contrast" => true,
            _ => system_dark(),
        };
        ui_of(self).set_dark(dark);
        self.apply_accent();
    }

    pub fn set_theme(&mut self, index: usize) {
        self.config.theme = ["system", "dark", "light"][index.min(2)].to_string();
        self.save_config();
        self.apply_theme();
    }

    pub fn setting_toggled(&mut self, key: &str, value: bool) {
        self.config.set_setting(key, value);
        self.save_config();
        if key == "group_by_status" || key == "expand_dependencies" {
            self.tree_toggled.clear();
            self.refresh_rows();
        }
        if key == "close_to_tray" {
            self.refresh_tray();
        }
        if key == "minimal_mode" {
            self.apply_minimal();
        }
    }

    pub fn set_parallel(&mut self, index: usize) {
        self.config.set_setting("parallel_downloads", PARALLEL[index.min(5)]);
        self.save_config();
    }

    fn load_settings_page(&self) {
        self.refresh_shortcuts();
        let ui = ui_of(self);
        ui.set_theme_index(match self.config.theme.as_str() {
            "dark" | "oled" | "contrast" => 1,
            "light" => 2,
            _ => 0,
        });
        ui.set_auto_check(self.config.setting_bool("auto_check", true));
        ui.set_group_by_status(self.config.setting_bool("group_by_status", true));
        ui.set_expand_deps(self.config.setting_bool("expand_dependencies", false));
        ui.set_details_on_select(self.config.setting_bool("details_on_select", true));
        let parallel = self.config.setting_i64("parallel_downloads", 3);
        ui.set_parallel_index(PARALLEL.iter().position(|p| *p == parallel).unwrap_or(2) as i32);
        let dir = config::data_dir().display().to_string();
        let note = if config::is_alpha_build() {
            tr!("Настройки alpha хранятся отдельно от основной версии: {0}. При первом запуске в них скопированы сборки и настройки Python-версии.", dir)
        } else {
            tr!("Сборки и настройки общие с Python-версией: {0}. Если вернуться на неё, всё останется на месте.", dir)
        };
        ui.set_data_dir(note.into());
        self.refresh_app_update();
        self.load_background_settings();
        self.load_game_settings();
        self.load_data_settings();
    }

    pub fn page_chosen(&mut self, page: i32) {
        let ui = ui_of(self);
        ui.set_page(page);
        match page {
            1 => self.open_catalog(),
            2 => self.refresh_history(),
            3 => self.refresh_stats(),
            5 => self.load_settings_page(),
            crate::downloads::PAGE => self.downloads_wake(),
            _ => {}
        }
    }

    pub fn copy_log(&mut self) {
        let text: Vec<String> = (0..self.log.row_count()).map(|i| self.log.row_data(i).unwrap().to_string()).collect();
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.join("\n"))) {
            Ok(()) => self.toast(tr!("Журнал скопирован"), 1),
            Err(e) => self.toast(&tr!("Не удалось скопировать: {0}", e), 3),
        }
    }

    /// Пункт меню «Ещё» (и те же действия из быстрых команд).
    pub fn more_action(&mut self, action: &str) {
        match action {
            "rollback" => self.rollback_last(),
            "reread" => self.reread(),
            "history" => self.page_chosen(2),
            "snapshot" => self.snapshot_action("create", -1),
            "crash" => self.crash_open(None),
            "bisect" => self.bisect_start(),
            "share" => self.share_open(),
            "import" => self.import_open(),
            "mrpack" => self.export_mrpack(),
            "curseforge" => self.export_curseforge(),
            "server-pack" => self.export_server_pack(),
            "server-json" => self.server_json_open(),
            "malware" => self.malware_scan(true),
            "integrity" => self.integrity_check(),
            "prune" => self.prune_backups(true),
            "migrate" => self.migrate_open(None),
            "speedup" => self.speedup_open(),
            "all-packs" => self.all_packs_open(),
            "migrate-ready" | "ready-dismiss" => self.readiness_action(action),
            _ => {}
        }
    }

    pub fn close_banner(&mut self) {
        self.banner_closed = true;
        ui_of(self).set_banner(SharedString::new());
    }
}

fn form_of(name: &str, p: &Profile) -> ProfileForm {
    ProfileForm {
        name: name.into(),
        path: p.mods_path.as_str().into(),
        game_version: p.game_version.as_str().into(),
        loader_index: LOADERS.iter().position(|l| *l == p.loader()).unwrap_or(0) as i32,
        channel_index: CHANNEL_KEYS.iter().position(|c| *c == p.channel).unwrap_or(1) as i32,
        source: p.source.as_str().into(),
    }
}

pub fn loader_title(loader: Loader) -> &'static str {
    match loader {
        Loader::Fabric => "Fabric",
        Loader::Quilt => "Quilt",
        Loader::Forge => "Forge",
        Loader::NeoForge => "NeoForge",
    }
}

fn kind_title(kind: &str) -> &'static str {
    match kind {
        "update" => tr!("Обновление"),
        "remove" => tr!("Удаление"),
        "install" => tr!("Установка"),
        "migrate" => tr!("Переход на другую версию игры"),
        "restore" | "snapshot" => tr!("Восстановление снимка"),
        "import" => tr!("Импорт"),
        "add" => tr!("Добавление файлов"),
        _ => tr!("Изменение"),
    }
}

fn describe(m: &transaction::Manifest) -> String {
    let mut parts = Vec::new();
    if !m.installed.is_empty() {
        parts.push(tr!("поставлено {0}: {1}", m.installed.len(), short_list(&m.installed)));
    }
    if !m.backed_up.is_empty() {
        let names: Vec<String> = m.backed_up.iter().map(|b| b.name.clone()).collect();
        parts.push(tr!("в бэкапе {0}: {1}", names.len(), short_list(&names)));
    }
    parts.join(" · ")
}

fn short_list(names: &[String]) -> String {
    let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    let more = names.len().saturating_sub(3);
    if more > 0 { tr!("{0} и ещё {1}", shown.join(", "), more) } else { shown.join(", ") }
}

/// Тёмная ли тема Windows (AppsUseLightTheme = 0).
fn system_dark() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "/v", "AppsUseLightTheme"])
            .creation_flags(0x0800_0000)
            .output();
        if let Ok(out) = output {
            return String::from_utf8_lossy(&out.stdout).contains("0x0");
        }
    }
    true
}

/// Создаёт состояние и подключает все обработчики окна.
pub fn init(ui: &AppWindow) {
    let weak = ui.as_weak();
    let icon_jobs = icons::start(Box::new(|project_id, pixels| {
        let _ = slint::invoke_from_event_loop(move || {
            let image = pixels.map(Image::from_rgba8);
            with_app(|app| app.icon_ready(project_id, image));
        });
    }));
    let rows = Rc::new(VecModel::default());
    let log = Rc::new(VecModel::default());
    let toasts = Rc::new(VecModel::default());
    ui.set_rows(ModelRc::from(rows.clone()));
    ui.set_log_lines(ModelRc::from(log.clone()));
    ui.set_toasts(ModelRc::from(toasts.clone()));
    ui.set_version(mmu_core::VERSION.into());

    let app = App {
        ui: weak,
        config: Config::load(),
        content: Content::Mods,
        results: HashMap::new(),
        checked_at: HashSet::new(),
        entries: Vec::new(),
        rows,
        checked: HashSet::new(),
        selected: None,
        category: Category::All,
        sort: Sort::Status,
        tree_toggled: HashSet::new(),
        query: String::new(),
        tag_keys: Vec::new(),
        tag: None,
        icons: HashMap::new(),
        icons_requested: HashSet::new(),
        icon_jobs,
        busy: false,
        cancel: Arc::new(AtomicBool::new(false)),
        generation: 0,
        log,
        toasts,
        pending: None,
        pending_cancel: None,
        pending_alt: None,
        instances: Vec::new(),
        chosen_instance: None,
        editing: None,
        banner_closed: false,
        history: Vec::new(),
        catalog: crate::catalog::CatalogState::new(),
        modpacks: crate::modpacks::ModpackState::new(),
        toast_actions: HashMap::new(),
        toast_next: 0,
        manual: None,
        tools: Default::default(),
        app_update: Default::default(),
        game: Default::default(),
        launch: Default::default(),
        background: Default::default(),
        maint: Default::default(),
        downloads: Default::default(),
        palette: Default::default(),
        onboarding: Default::default(),
    };
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    ui.on_profile_chosen(|i| { with_app(|a| a.choose_profile(i as usize)); });
    ui.on_add_profile(|| { with_app(|a| a.open_profile_dialog(None)); });
    ui.on_page_chosen(|p| { with_app(|a| a.page_chosen(p)); });
    ui.on_profile_menu(|i, action| { with_app(|a| a.profile_menu(i as usize, &action)); });
    ui.on_toast_action(|key| { with_app(|a| a.toast_clicked(key)); });
    ui.on_edit_profile(|| {
        with_app(|a| {
            let name = a.config.current_profile.clone();
            a.open_profile_dialog(Some(name));
        });
    });
    ui.on_play(|| { with_app(|a| a.play()); });
    ui.on_check(|| {
        with_app(|a| {
            a.forget_results();
            a.check();
        });
    });
    ui.on_update_all(|| { with_app(|a| a.update(Vec::new())); });
    ui.on_cancel(|| { with_app(|a| a.cancel()); });
    ui.on_content_chosen(|i| { with_app(|a| a.set_content(i as usize)); });
    ui.on_channel_chosen(|i| { with_app(|a| a.set_channel(i as usize)); });
    ui.on_open_folder(|| { with_app(|a| a.open_folder()); });
    ui.on_category_chosen(|i| { with_app(|a| a.set_category(i as usize)); });
    ui.on_query_changed(|q| { with_app(|a| a.set_query(&q)); });
    ui.on_tag_chosen(|i| { with_app(|a| a.set_tag(i as usize)); });
    ui.on_sort_chosen(|i| { with_app(|a| a.set_sort(i as usize)); });
    ui.on_view_chosen(|i| { with_app(|a| a.set_view(i as usize)); });
    ui.on_row_expand(|k| { with_app(|a| a.row_expand(&k)); });
    ui.on_check_all(|v| { with_app(|a| a.check_all(v)); });
    ui.on_row_clicked(|k| { with_app(|a| a.row_clicked(&k)); });
    ui.on_row_toggled(|k, v| { with_app(|a| a.row_toggled(&k, v)); });
    ui.on_row_update(|k| { with_app(|a| a.update(vec![k.to_string()])); });
    ui.on_row_action(|k, action| { with_app(|a| a.row_action(&k, &action)); });
    ui.on_details_close(|| {
        with_app(|a| {
            a.selected = None;
            a.refresh_rows();
        });
    });
    ui.on_details_action(|action| {
        with_app(|a| {
            if let Some(file) = a.selected.clone() {
                a.row_action(&file, &action);
            }
        });
    });
    ui.on_note_edited(|t| { with_app(|a| a.note_edited(&t)); });
    ui.on_bulk(|action| { with_app(|a| a.bulk(&action)); });
    ui.on_more(|action| {
        with_app(|a| a.more_action(&action));
    });
    ui.on_tr_ok(|| { with_app(|a| a.transfer_ok()); });
    ui.on_tr_cancel(|| { with_app(|a| a.transfer_cancel()); });
    ui.on_td_check_toggled(|v| { with_app(|a| a.text_check_toggled(v)); });
    ui.on_td_copy(|| { with_app(|a| a.text_copy()); });
    ui.on_td_ok(|| { with_app(|a| a.text_ok()); });
    ui.on_td_cancel(|| { with_app(|a| a.text_cancel()); });
    ui.on_cd_item_toggled(|i, v| { with_app(|a| a.choice_toggled(i as usize, v)); });
    ui.on_cd_pick_changed(|i| { with_app(|a| a.choice_picked(i as usize)); });
    ui.on_cd_ok(|| { with_app(|a| a.choice_ok()); });
    ui.on_cd_cancel(|| { with_app(|a| a.choice_cancel()); });
    ui.on_backup_days_chosen(|i| { with_app(|a| a.set_backup_days(i as usize)); });
    ui.on_backup_mb_chosen(|i| { with_app(|a| a.set_backup_mb(i as usize)); });
    ui.on_backups_prune(|| {
        with_app(|a| {
            a.prune_backups(true);
            a.load_data_settings();
        });
    });
    ui.on_settings_export(|| { with_app(|a| a.settings_export()); });
    ui.on_settings_import(|| { with_app(|a| a.settings_import()); });
    ui.on_return_python(|| { with_app(|a| a.return_python()); });
    ui.on_preset_action(|action, i| { with_app(|a| a.preset_action(&action, i)); });
    ui.on_close_banner(|| { with_app(|a| a.close_banner()); });
    ui.on_history_rollback(|i| { with_app(|a| a.history_rollback(i as usize)); });
    ui.on_history_refresh(|| { with_app(|a| a.refresh_history()); });
    ui.on_log_copy(|| { with_app(|a| a.copy_log()); });
    ui.on_open_data_dir(|| {
        let dir = config::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        ops::open(&dir.display().to_string());
    });
    ui.on_open_url(|u| ops::open(&u));
    ui.on_theme_chosen(|i| { with_app(|a| a.set_theme(i as usize)); });
    ui.on_setting_toggled(|k, v| { with_app(|a| a.setting_toggled(&k, v)); });
    ui.on_app_update_run(|install| { with_app(|a| a.app_update_run(install)); });
    ui.on_snapshot(|action, i| { with_app(|a| a.snapshot_action(&action, i)); });
    ui.on_bisect(|action| { with_app(|a| a.bisect_action(&action)); });
    ui.on_crash_file_chosen(|i| { with_app(|a| a.crash_analyze(i.max(0) as usize)); });
    ui.on_crash_suspect(|k, action| { with_app(|a| a.crash_suspect(&k, &action)); });
    ui.on_crash_open_file(|| { with_app(|a| a.crash_open_file()); });
    ui.on_crash_bisect(|| { with_app(|a| a.bisect_start()); });
    ui.on_crash_close(|| { with_app(|a| ui_of(a).set_crash_visible(false)); });
    ui.on_parallel_chosen(|i| { with_app(|a| a.set_parallel(i as usize)); });
    ui.on_profile_browse(|| { with_app(|a| a.profile_browse()); });
    ui.on_profile_detect(|| { with_app(|a| a.profile_detect()); });
    ui.on_profile_instance(|i| { with_app(|a| a.profile_instance(i as usize)); });
    ui.on_profile_save(|f| { with_app(|a| a.profile_save(f)); });
    ui.on_profile_remove(|| { with_app(|a| a.profile_remove(None)); });
    ui.on_profile_cancel(|| {
        with_app(|a| {
            a.editing = None;
            ui_of(a).set_profile_dialog(false);
        });
    });
    ui.on_confirm_ok_clicked(|| { with_app(|a| a.confirm_answer(true)); });
    ui.on_confirm_cancel(|| { with_app(|a| a.confirm_answer(false)); });
    ui.on_confirm_alt_clicked(|| { with_app(|a| a.confirm_alt_answer()); });
    ui.on_loader_clicked(|| { with_app(|a| a.loader_clicked()); });
    ui.on_crash_fix(|action| { with_app(|a| a.crash_fix(&action)); });
    ui.on_bisect_timeout_chosen(|i| { with_app(|a| a.set_bisect_timeout(i.max(0) as usize)); });

    crate::catalog::connect(ui);
    crate::all_packs::connect(ui);
    crate::downloads::connect(ui);
    crate::palette::connect(ui);
    crate::onboarding::connect(ui);
    crate::stats::connect(ui);
    crate::modpacks::connect(ui);
    crate::modpack_tools::connect(ui);
    crate::manual::connect(ui);
    crate::background::connect(ui);
    with_app(|a| {
        a.apply_theme();
        a.apply_minimal();
        a.log(&tr!("Minecraft Mod Updater {0} (Rust) запущен", mmu_core::VERSION));
        a.open_profile();
        a.maybe_onboarding();
        a.app_update_startup();
        a.game_watch_start();
    });
}

/// Открывает сборку по пути из командной строки (для проверки и ярлыков).
/// Файл .mrpack из аргументов запуска.
pub fn open_modpack_file(path: &Path) {
    with_app(|a| a.open_modpack_file(path));
}

pub fn open_path(path: &Path) {
    with_app(|a| {
        let found = detect::detect(path);
        let game_dir = found.mods_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| path.to_path_buf());
        let existing = a.config.profiles.iter().position(|(_, p)| Path::new(&p.mods_path) == game_dir);
        match existing {
            Some(i) => a.choose_profile(i),
            None => {
                let inst = launch::instance_dir(&game_dir);
                let name = a.config.unique_name(&inst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let mut profile = Profile { mods_path: game_dir.display().to_string(), ..Default::default() };
                if let Some(v) = found.game_version {
                    profile.game_version = v;
                }
                if let Some(l) = found.loader {
                    profile.loader = l.as_str().to_string();
                }
                if inst.join("mmc-pack.json").is_file() {
                    profile.source = "prism".into();
                }
                a.drop_placeholder();
                a.config.profiles.insert(name.clone(), profile);
                a.config.current_profile = name;
                a.save_config();
                a.open_profile();
            }
        }
    });
}

/// Первая буква — заглавная.
pub(crate) fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
