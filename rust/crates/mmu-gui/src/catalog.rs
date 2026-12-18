//! Страница «Каталог»: поиск на Modrinth, панель проекта, установка в текущую сборку.

use mmu_core::tr;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use mmu_core::catalog::{self, Sources};
use mmu_core::content::Content;
use mmu_core::curseforge;
use mmu_core::modrinth::{Client, SearchHit, SearchQuery};
use mmu_core::{ops, view};
use slint::{Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::app::{post, ui_of, with_app, App};
use crate::{AppWindow, HitDetails, HitRow};

const SORTS: [&str; 5] = ["relevance", "downloads", "updated", "newest", "follows"];
const PAGE: u64 = 30;
const TYPES: [&str; 5] = ["mod", "shader", "resourcepack", "datapack", "modpack"];

pub struct CatalogState {
    content: usize,
    /// 0 — Modrinth, 1 — CurseForge
    source: usize,
    query: String,
    sort: usize,
    category_keys: Vec<String>,
    category: Option<String>,
    categories_cache: HashMap<String, Vec<(String, String)>>,
    only_version: bool,
    hits: Vec<SearchHit>,
    total: u64,
    generation: u64,
    selected: Option<String>,
    installing: HashSet<String>,
    /// Поставленные в этом запуске: (сборка, проект)
    pub(crate) installed_now: HashSet<(String, String)>,
    rows: Rc<VecModel<HitRow>>,
    debounce: slint::Timer,
    opened: bool,
    panel_generation: u64,
}

impl CatalogState {
    pub fn new() -> Self {
        Self {
            content: 0,
            source: 0,
            query: String::new(),
            sort: 0,
            category_keys: Vec::new(),
            category: None,
            categories_cache: HashMap::new(),
            only_version: true,
            hits: Vec::new(),
            total: 0,
            generation: 0,
            selected: None,
            installing: HashSet::new(),
            installed_now: HashSet::new(),
            rows: Rc::new(VecModel::default()),
            debounce: slint::Timer::default(),
            opened: false,
            panel_generation: 0,
        }
    }

    fn content(&self) -> Option<Content> {
        Content::ALL.get(self.content).copied()
    }

    fn site(&self) -> &'static str {
        if self.source == 1 { "CurseForge" } else { "Modrinth" }
    }

    /// Ключ кэша категорий: источник и тип проекта.
    fn categories_key(&self) -> String {
        format!("{}:{}", self.source, TYPES[self.content])
    }
}

/// 19 300 000 → «19,3 млн», 732 000 → «732 тыс».
pub fn format_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => tr!("{0} тыс", (n as f64 / 1000.0).round()),
        _ => tr!("{0} млн", format!("{:.1}", n as f64 / 1_000_000.0)).replace('.', ","),
    }
}

fn letter(title: &str) -> SharedString {
    title.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into()
}

fn side_text(client: &str, server: &str) -> String {
    let word = |s: &str| match s {
        "required" => tr!("нужен"),
        "optional" => tr!("по желанию"),
        "unsupported" => tr!("не нужен"),
        _ => tr!("неизвестно"),
    };
    if client.is_empty() && server.is_empty() {
        String::new()
    } else {
        tr!("клиент — {0}, сервер — {1}", word(client), word(server))
    }
}

/// Markdown/HTML описания → простой текст (картинки и разметка убираются).
fn plain_text(body: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in body.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let lines: Vec<String> = out
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim().replace("**", "").replace("__", ""))
        .filter(|l| !l.starts_with("![") && !l.starts_with("[!["))
        .collect();
    let mut text = lines.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    let text = text.trim().to_string();
    if text.chars().count() > 4000 {
        text.chars().take(4000).collect::<String>() + "…"
    } else {
        text
    }
}

impl App {
    pub(crate) fn installed_ids(&self, content: Content) -> HashSet<String> {
        let profile = self.config.current_profile.clone();
        let mut ids: HashSet<String> = match self.results.get(&(profile.clone(), content)) {
            Some(entries) => entries.iter().filter_map(|e| e.project_id.clone()).collect(),
            None if self.content == content => self.entries.iter().filter_map(|e| e.project_id.clone()).collect(),
            None => HashSet::new(),
        };
        ids.extend(self.catalog.installed_now.iter().filter(|(p, _)| *p == profile).map(|(_, id)| id.clone()));
        ids
    }

    pub fn open_catalog(&mut self) {
        let ui = ui_of(self);
        ui.set_cat_hits(ModelRc::from(self.catalog.rows.clone()));
        ui.set_cat_cf_available(curseforge::available());
        ui.set_cat_source(self.catalog.source as i32);
        if !self.catalog.opened {
            self.catalog.opened = true;
            self.catalog_search(false);
            self.load_categories();
        } else {
            self.refresh_hits();
        }
        self.update_catalog_subtitle();
    }

    fn update_catalog_subtitle(&self) {
        let profile = self.config.profile();
        let site = self.catalog.site();
        let text = match self.catalog.content() {
            None => tr!("Готовые сборки с {0}: ставятся новой сборкой — со всеми модами, настройками и ресурспаками.", site),
            Some(c) => tr!("{0} с {1} для Minecraft {2}{3} — ставятся в сборку «{4}»", c.title(), site, profile.game_version, if c == Content::Mods { format!(" · {}", crate::app::loader_title(profile.loader())) } else { String::new() }, self.config.current_profile),
        };
        ui_of(self).set_cat_subtitle(text.into());
    }

    fn load_categories(&mut self) {
        let key = self.catalog.categories_key();
        if let Some(list) = self.catalog.categories_cache.get(&key).cloned() {
            self.show_categories(list);
            return;
        }
        if self.catalog.source == 1 {
            let project_type = TYPES[self.catalog.content];
            std::thread::spawn(move || {
                let list: Vec<(String, String)> = curseforge::Client::default()
                    .categories(project_type)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(id, name)| (id.to_string(), name))
                    .collect();
                post(move |app| {
                    app.catalog.categories_cache.insert(key.clone(), list.clone());
                    if app.catalog.categories_key() == key {
                        app.show_categories(list);
                    }
                });
            });
            return;
        }
        std::thread::spawn(move || {
            let all = Client::default().categories().unwrap_or_default();
            post(move |app| {
                for t in TYPES {
                    let mut list: Vec<(String, String)> = all
                        .iter()
                        .filter(|c| c["project_type"] == t && c["header"] != "resolutions" && c["header"] != "performance impact" || (c["project_type"] == t && t == "shader"))
                        .filter_map(|c| c["name"].as_str().map(|n| (n.to_string(), view::category_label(n).to_string())))
                        .collect();
                    list.sort_by(|a, b| a.1.cmp(&b.1));
                    list.dedup();
                    app.catalog.categories_cache.insert(format!("0:{t}"), list);
                }
                if let Some(list) = app.catalog.categories_cache.get(&app.catalog.categories_key()).cloned() {
                    app.show_categories(list);
                }
            });
        });
    }

    fn show_categories(&mut self, list: Vec<(String, String)>) {
        self.catalog.category_keys = list.iter().map(|(k, _)| k.clone()).collect();
        let mut titles: Vec<SharedString> = vec![tr!("Все категории").into()];
        titles.extend(list.iter().map(|(_, t)| SharedString::from(t.as_str())));
        let ui = ui_of(self);
        ui.set_cat_categories(ModelRc::new(VecModel::from(titles)));
        let index = self.catalog.category.as_ref().and_then(|c| self.catalog.category_keys.iter().position(|k| k == c));
        ui.set_cat_category(index.map(|i| i as i32 + 1).unwrap_or(0));
    }

    /// Поиск с начала (`more` — следующая страница).
    pub fn catalog_search(&mut self, more: bool) {
        self.catalog.generation += 1;
        let generation = self.catalog.generation;
        let profile = self.config.profile().clone();
        let content = self.catalog.content;
        let query = self.catalog.query.clone();
        let sort = SORTS[self.catalog.sort.min(4)];
        let category = self.catalog.category.clone();
        let only_version = self.catalog.only_version;
        let offset = if more { self.catalog.hits.len() as u64 } else { 0 };
        let source = self.catalog.source;
        let ui = ui_of(self);
        ui.set_cat_searching(true);
        ui.set_cat_error(SharedString::new());
        if !more {
            self.catalog.hits.clear();
            self.catalog.rows.set_vec(Vec::new());
        }
        std::thread::spawn(move || {
            let loader = profile.loader();
            let loaders: Vec<&str> = match Content::ALL.get(content) {
                Some(Content::Mods) => vec![loader.as_str()],
                Some(Content::Shaders) => vec![],
                _ => vec![],
            };
            let q = SearchQuery {
                query: &query,
                project_type: TYPES[content],
                game_version: only_version.then_some(profile.game_version.as_str()),
                loaders: if only_version { loaders } else { vec![] },
                categories: category.iter().map(String::as_str).collect(),
                index: sort,
                offset,
                limit: PAGE,
            };
            let result = if source == 1 { curseforge::Client::default().search(&q) } else { Client::default().search(&q) };
            post(move |app| app.search_done(generation, more, result));
        });
    }

    fn search_done(&mut self, generation: u64, more: bool, result: anyhow::Result<mmu_core::modrinth::SearchResult>) {
        if generation != self.catalog.generation {
            return;
        }
        let ui = ui_of(self);
        ui.set_cat_searching(false);
        match result {
            Ok(found) => {
                if !more {
                    self.catalog.hits.clear();
                }
                self.catalog.total = found.total_hits;
                self.catalog.hits.extend(found.hits);
                self.refresh_hits();
            }
            Err(e) => {
                ui.set_cat_error(format!("{e:#}").into());
                self.refresh_hits();
            }
        }
    }

    fn hit_row(&self, hit: &SearchHit, installed: &HashSet<String>) -> HitRow {
        let icon = self.icons.get(&hit.project_id).cloned();
        let tags: Vec<&str> = hit
            .display_categories
            .iter()
            .chain(hit.categories.iter())
            .map(String::as_str)
            .filter(|c| !view::is_loader_category(c))
            .map(view::category_label)
            .collect::<Vec<_>>();
        let mut unique: Vec<&str> = Vec::new();
        for t in tags {
            if !unique.contains(&t) {
                unique.push(t);
            }
        }
        HitRow {
            id: hit.project_id.as_str().into(),
            title: hit.title.as_str().into(),
            author: hit.author.as_str().into(),
            description: hit.description.split_whitespace().collect::<Vec<_>>().join(" ").into(),
            downloads: format_count(hit.downloads).into(),
            tags: unique.iter().take(4).copied().collect::<Vec<_>>().join(" · ").into(),
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
            letter: letter(&hit.title),
            installed: installed.contains(&hit.project_id),
            installing: self.catalog.installing.contains(&hit.project_id),
            selected: self.catalog.selected.as_deref() == Some(hit.project_id.as_str()),
        }
    }

    pub fn refresh_hits(&mut self) {
        let installed = match self.catalog.content() {
            Some(c) => self.installed_ids(c),
            None => self.installed_modpacks(),
        };
        let rows: Vec<HitRow> = self.catalog.hits.iter().map(|h| self.hit_row(h, &installed)).collect();
        for hit in &self.catalog.hits {
            if let Some(url) = &hit.icon_url {
                if !self.icons.contains_key(&hit.project_id) && self.icons_requested.insert(hit.project_id.clone()) {
                    let _ = self.icon_jobs.send(crate::icons::Job { project_id: hit.project_id.clone(), url: url.clone() });
                }
            }
        }
        self.catalog.rows.set_vec(rows);
        let ui = ui_of(self);
        let shown = self.catalog.hits.len() as u64;
        ui.set_cat_found(if self.catalog.total > 0 {
            tr!("Найдено: {0} · показано {1}", format_count(self.catalog.total), shown).into()
        } else {
            SharedString::new()
        });
        ui.set_cat_can_more(shown < self.catalog.total);
        ui.set_cat_content(self.catalog.content as i32);
        self.refresh_panel_flags(&installed);
    }

    fn refresh_panel_flags(&self, installed: &HashSet<String>) {
        let ui = ui_of(self);
        let mut panel = ui.get_cat_panel();
        if panel.id.is_empty() {
            return;
        }
        panel.installed = installed.contains(panel.id.as_str());
        panel.installing = self.catalog.installing.contains(panel.id.as_str());
        ui.set_cat_panel(panel);
    }

    pub fn catalog_icon_ready(&mut self, project_id: &str, image: &Image) {
        for i in 0..self.catalog.rows.row_count() {
            let mut row = self.catalog.rows.row_data(i).unwrap();
            if row.id == project_id {
                row.icon = image.clone();
                row.has_icon = true;
                self.catalog.rows.set_row_data(i, row);
            }
        }
        let ui = ui_of(self);
        let mut panel = ui.get_cat_panel();
        if panel.id == project_id {
            panel.icon = image.clone();
            panel.has_icon = true;
            ui.set_cat_panel(panel);
        }
    }

    pub fn catalog_select(&mut self, id: &str) {
        let Some(hit) = self.catalog.hits.iter().find(|h| h.project_id == id).cloned() else { return };
        self.catalog.selected = Some(id.to_string());
        let installed = match self.catalog.content() {
            Some(c) => self.installed_ids(c),
            None => self.installed_modpacks(),
        };
        let icon = self.icons.get(id).cloned();
        let updated = view::format_date(&hit.date_modified);
        let ui = ui_of(self);
        ui.set_cat_panel(HitDetails {
            id: id.into(),
            title: hit.title.as_str().into(),
            author: hit.author.as_str().into(),
            description: hit.description.as_str().into(),
            stats: tr!("↓ {0} · ♥ {1} · обновлён {2}", format_count(hit.downloads), format_count(hit.follows), updated).into(),
            categories: hit
                .categories
                .iter()
                .filter(|c| !view::is_loader_category(c))
                .map(|c| view::category_label(c))
                .collect::<Vec<_>>()
                .join(", ")
                .into(),
            side: side_text(&hit.client_side, &hit.server_side).into(),
            license: SharedString::new(),
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
            letter: letter(&hit.title),
            installed: installed.contains(id),
            installing: self.catalog.installing.contains(id),
            gallery: ModelRc::default(),
            body: SharedString::new(),
        });
        ui.set_cat_panel_visible(true);
        self.refresh_hits();

        // Описание, лицензия и скриншоты — отдельным запросом
        self.catalog.panel_generation += 1;
        let generation = self.catalog.panel_generation;
        let id = id.to_string();
        std::thread::spawn(move || {
            let client = Client::default();
            let project = if curseforge::is_curseforge(&id) { curseforge::Client::default().project(&id) } else { client.project(&id) };
            let Ok(project) = project else { return };
            let body = plain_text(project["body"].as_str().unwrap_or(""));
            let license = project["license"]["name"].as_str().or(project["license"]["id"].as_str()).unwrap_or("").to_string();
            let urls: Vec<String> = project["gallery"]
                .as_array()
                .map(|g| g.iter().filter_map(|i| i["url"].as_str().map(str::to_string)).take(4).collect())
                .unwrap_or_default();
            post(move |app| {
                if app.catalog.panel_generation != generation {
                    return;
                }
                let ui = ui_of(app);
                let mut panel = ui.get_cat_panel();
                panel.body = body.into();
                panel.license = license.into();
                ui.set_cat_panel(panel);
            });
            let mut pixels: Vec<SharedPixelBuffer<Rgba8Pixel>> = Vec::new();
            for url in urls {
                let Ok(resp) = client.agent().get(&url).call() else { continue };
                let mut bytes = Vec::new();
                use std::io::Read;
                if resp.into_reader().take(8 * 1024 * 1024).read_to_end(&mut bytes).is_err() {
                    continue;
                }
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let thumb = img.thumbnail(720, 405).to_rgba8();
                    let (w, h) = thumb.dimensions();
                    pixels.push(SharedPixelBuffer::clone_from_slice(thumb.as_raw(), w, h));
                }
            }
            if pixels.is_empty() {
                return;
            }
            post(move |app| {
                if app.catalog.panel_generation != generation {
                    return;
                }
                let images: Vec<Image> = pixels.into_iter().map(Image::from_rgba8).collect();
                let ui = ui_of(app);
                let mut panel = ui.get_cat_panel();
                panel.gallery = ModelRc::new(VecModel::from(images));
                ui.set_cat_panel(panel);
            });
        });
    }

    pub fn catalog_install(&mut self, id: &str) {
        let Some(content) = self.catalog.content() else {
            let title = self.catalog.hits.iter().find(|h| h.project_id == id).map(|h| h.title.clone()).unwrap_or_default();
            self.open_modpack(id, &title);
            return;
        };
        let Some(dir) = self.content_dir_for(content) else {
            self.toast(
                if content.per_world() { tr!("Датапаки ставятся в мир — сначала создайте мир в игре") } else { tr!("У сборки не указана папка игры") },
                3,
            );
            return;
        };
        if self.catalog.installing.contains(id) {
            return;
        }
        self.catalog.installing.insert(id.to_string());
        self.refresh_hits();
        let profile = self.config.profile().clone();
        let installed = self.installed_ids(content);
        let id = id.to_string();
        let title = self.catalog.hits.iter().find(|h| h.project_id == id).map(|h| h.title.clone()).unwrap_or_else(|| id.clone());
        std::thread::spawn(move || {
            let client = Sources::default();
            let plan = catalog::resolve(&client, &id, &profile.game_version, profile.loader(), profile.channel(), content, &installed);
            let names = plan.as_ref().map(|p| catalog::titles(&client, p)).unwrap_or_default();
            post(move |app| app.catalog_plan_ready(id, title, dir, plan, names));
        });
    }

    fn catalog_plan_ready(
        &mut self,
        id: String,
        title: String,
        dir: std::path::PathBuf,
        plan: anyhow::Result<catalog::Plan>,
        names: Vec<String>,
    ) {
        let plan = match plan {
            Ok(plan) if !plan.items.is_empty() => plan,
            Ok(_) => {
                self.catalog.installing.remove(&id);
                self.refresh_hits();
                let profile = self.config.profile();
                self.toast(&tr!("У «{0}» нет версии для Minecraft {1} · {2}", title, profile.game_version, profile.loader()), 2);
                return;
            }
            Err(e) => {
                self.catalog.installing.remove(&id);
                self.refresh_hits();
                self.toast(&tr!("Не удалось подобрать версию «{0}»: {1}", title, format!("{:#}", e)), 3);
                return;
            }
        };
        // Автор CurseForge запретил скачивание программами: файл — только со страницы в браузере
        let manual: Vec<(String, String)> = plan
            .items
            .iter()
            .zip(&names)
            .filter_map(|((_, v), n)| v.primary_file().filter(|f| f.url.is_empty()).map(|f| (n.clone(), f.manual_url.clone())))
            .collect();
        if !manual.is_empty() {
            self.catalog.installing.remove(&id);
            self.refresh_hits();
            let titles: Vec<&str> = manual.iter().map(|(n, _)| n.as_str()).collect();
            let urls: Vec<String> = manual.iter().map(|(_, u)| u.clone()).filter(|u| !u.is_empty()).collect();
            self.toast_with(
                &tr!("Автор разрешает скачивать только с сайта CurseForge: {0}. Скачайте файл и положите в папку сборки.", titles.join(", ")),
                2,
                tr!("Открыть страницу"),
                20,
                move |_| urls.iter().for_each(|u| ops::open(u)),
            );
            return;
        }
        if plan.items.len() == 1 {
            self.catalog_run_install(id, dir, plan, names);
            return;
        }
        let deps = names[1..].join(", ");
        let text = tr!("Вместе с «{0}» поставятся обязательные зависимости: {1}.", names[0], deps);
        let cancel_id = id.clone();
        self.confirm_or(
            &tr!("Установить {0} файла?", plan.items.len()),
            &text,
            tr!("Установить"),
            move |app| app.catalog_run_install(id, dir, plan, names),
            move |app| {
                app.catalog.installing.remove(&cancel_id);
                app.refresh_hits();
            },
        );
    }

    fn catalog_run_install(&mut self, id: String, dir: std::path::PathBuf, plan: catalog::Plan, names: Vec<String>) {
        let profile_name = self.config.current_profile.clone();
        self.log(&tr!("Установка из каталога: {0} → {1}", names.join(", "), dir.display()));
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let dl = self.track(&tr!("Установка: {0}", names.join(", ")), "mods", cancel.clone());
        std::thread::spawn(move || {
            let client = Client::default();
            let outcomes = mmu_core::downloads::with_job(Some(dl.clone()), || {
                catalog::install(client.agent(), &plan.items, &names, &dir, &|_, _, _| {}, &cancel)
            });
            crate::downloads::finish_outcomes(&dl, &outcomes, cancel.load(std::sync::atomic::Ordering::Relaxed));
            let ids: Vec<String> = plan.items.iter().map(|(p, _)| p.clone()).collect();
            post(move |app| {
                app.catalog.installing.remove(&id);
                let ok: Vec<&str> = names.iter().zip(&outcomes).filter(|(_, o)| o.is_ok()).map(|(n, _)| n.as_str()).collect();
                let failed: Vec<String> = names
                    .iter()
                    .zip(&outcomes)
                    .filter(|(_, o)| !o.is_ok())
                    .map(|(n, o)| format!("{n} ({o:?})"))
                    .collect();
                for (pid, outcome) in ids.iter().zip(&outcomes) {
                    if outcome.is_ok() {
                        app.catalog.installed_now.insert((profile_name.clone(), pid.clone()));
                    }
                }
                if failed.is_empty() {
                    app.toast(&tr!("Установлено: {0}", ok.join(", ")), 1);
                } else {
                    app.toast(&tr!("Установлено: {0}. Не удалось: {1}", ok.len(), failed.join(", ")), 3);
                }
                if app.config.current_profile == profile_name {
                    app.forget_results();
                }
                app.refresh_hits();
            });
        });
    }

    pub fn catalog_set_source(&mut self, index: usize) {
        if self.catalog.source == index || (index == 1 && !curseforge::available()) {
            return;
        }
        self.catalog.source = index.min(1);
        self.catalog.category = None;
        self.catalog.selected = None;
        let ui = ui_of(self);
        ui.set_cat_source(self.catalog.source as i32);
        ui.set_cat_panel_visible(false);
        self.update_catalog_subtitle();
        self.load_categories();
        self.catalog_search(false);
    }

    pub fn catalog_set_content(&mut self, index: usize) {
        if self.catalog.content == index {
            return;
        }
        self.catalog.content = index.min(4);
        self.catalog.category = None;
        self.catalog.selected = None;
        ui_of(self).set_cat_panel_visible(false);
        self.update_catalog_subtitle();
        self.load_categories();
        self.catalog_search(false);
    }

    /// Открыть каталог с готовым поиском: «Замена» заброшенного мода — та же категория, популярные сверху.
    pub fn catalog_search_like(&mut self, content: usize, query: String, category: Option<String>) {
        let ui = ui_of(self);
        self.catalog.content = content.min(4);
        self.catalog.query = query.clone();
        self.catalog.sort = 1;
        self.catalog.category = category;
        self.catalog.selected = None;
        self.catalog.opened = true;
        ui.set_cat_query(query.into());
        ui.set_cat_sort(1);
        ui.set_cat_panel_visible(false);
        ui.set_cat_hits(ModelRc::from(self.catalog.rows.clone()));
        ui.set_page(1);
        self.update_catalog_subtitle();
        self.load_categories();
        self.catalog_search(false);
    }

    pub fn catalog_query(&mut self, text: &str) {
        self.catalog.query = text.to_string();
        self.catalog.debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(350), || {
            with_app(|app| app.catalog_search(false));
        });
    }
}

pub fn connect(ui: &AppWindow) {
    ui.on_cat_content_chosen(|i| { with_app(|a| a.catalog_set_content(i as usize)); });
    ui.on_cat_source_chosen(|i| { with_app(|a| a.catalog_set_source(i as usize)); });
    ui.on_cat_query_changed(|t| { with_app(|a| a.catalog_query(&t)); });
    ui.on_cat_sort_chosen(|i| {
        with_app(|a| {
            a.catalog.sort = i as usize;
            a.catalog_search(false);
        });
    });
    ui.on_cat_category_chosen(|i| {
        with_app(|a| {
            a.catalog.category = if i <= 0 { None } else { a.catalog.category_keys.get(i as usize - 1).cloned() };
            a.catalog_search(false);
        });
    });
    ui.on_cat_only_version_toggled(|v| {
        with_app(|a| {
            a.catalog.only_version = v;
            a.catalog_search(false);
        });
    });
    ui.on_cat_hit_clicked(|id| { with_app(|a| a.catalog_select(&id)); });
    ui.on_cat_install(|id| { with_app(|a| a.catalog_install(&id)); });
    ui.on_cat_more(|| { with_app(|a| a.catalog_search(true)); });
    ui.on_cat_from_file(|| {
        with_app(|a| {
            let file = rfd::FileDialog::new().set_title(tr!("Файл сборки")).add_filter(tr!("Сборка Modrinth или CurseForge"), &["mrpack", "zip"]).pick_file();
            if let Some(path) = file {
                a.open_modpack_file(&path);
            }
        });
    });
    ui.on_cat_panel_close(|| {
        with_app(|a| {
            a.catalog.selected = None;
            ui_of(a).set_cat_panel_visible(false);
            a.refresh_hits();
        });
    });
    ui.on_cat_open_page(|id| {
        with_app(|a| {
            let Some(hit) = a.catalog.hits.iter().find(|h| h.project_id == id.as_str()) else { return };
            if !hit.page_url.is_empty() {
                ops::open(&hit.page_url);
            } else {
                let slug = if hit.slug.is_empty() { hit.project_id.clone() } else { hit.slug.clone() };
                ops::open(&format!("https://modrinth.com/{}/{slug}", TYPES[a.catalog.content]));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_text() {
        assert_eq!(format_count(950), "950");
        assert_eq!(format_count(732_000), "732 тыс");
        assert_eq!(format_count(19_300_000), "19,3 млн");
        assert_eq!(plain_text("# Title\n<p>Hello **world**</p>\n![img](x.png)\n\n\n\nEnd"), "Title\nHello world\n\nEnd");
    }
}
