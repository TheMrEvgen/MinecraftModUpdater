//! Окно «Моды во всех сборках»: поиск мода по всем сборкам и (по желанию) экономия места жёсткими ссылками.

use std::collections::HashSet;

use mmu_core::all_packs::{self, Linked, Row};
use mmu_core::i18n::plural;
use mmu_core::tr;
use mmu_core::view::format_size;
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, App};
use crate::PackRow;

/// Сколько модов показывать в списке — больше человеку не просмотреть.
const SHOWN: usize = 300;

#[derive(Default)]
pub struct PacksState {
    rows: Vec<Row>,
    groups: Vec<Vec<Linked>>,
    /// Раскрытые моды (по названию)
    expanded: HashSet<String>,
    /// Окно открыто — ответы фоновых задач после закрытия не нужны
    open: bool,
}

impl App {
    pub fn all_packs_open(&mut self) {
        let ui = ui_of(self);
        ui.set_ap_query(SharedString::new());
        ui.set_ap_summary(tr!("Читаем сборки…").into());
        ui.set_ap_rows(ModelRc::default());
        ui.set_ap_space_title(SharedString::new());
        ui.set_ap_can_link(false);
        ui.set_ap_visible(true);
        self.maint.packs = PacksState { open: true, ..Default::default() };
        let profiles = self.config.profiles.clone();
        std::thread::spawn(move || {
            let rows = all_packs::collect(&profiles);
            let groups = all_packs::duplicate_groups(&rows);
            post(move |app| app.all_packs_loaded(rows, groups));
        });
    }

    fn all_packs_loaded(&mut self, rows: Vec<Row>, groups: Vec<Vec<Linked>>) {
        if !self.maint.packs.open {
            return;
        }
        let ui = ui_of(self);
        let packs: HashSet<&str> = rows.iter().map(|r| r.pack.as_str()).collect();
        ui.set_ap_summary(tr!("Сборок: {0} · модов: {1}", packs.len(), rows.len()).into());
        if groups.is_empty() {
            ui.set_ap_space_title(SharedString::new());
        } else {
            let files = all_packs::extra_files(&groups);
            let word = plural(files as u64, tr!("файл"), tr!("файла"), tr!("файлов"));
            ui.set_ap_space_title(
                tr!("Одинаковые файлы в разных сборках: {0} {1} — можно освободить {2}", files, word, format_size(all_packs::savings(&groups))).into(),
            );
            ui.set_ap_space_text(
                tr!("Одинаковые файлы модов можно хранить на диске один раз (жёсткие ссылки): файлы останутся на своих местах, моды и сборки не изменятся, а обновление в одной сборке не затронет другие.").into(),
            );
            ui.set_ap_can_link(true);
        }
        self.maint.packs.rows = rows;
        self.maint.packs.groups = groups;
        self.all_packs_fill();
    }

    pub fn all_packs_fill(&self) {
        let ui = ui_of(self);
        let query = ui.get_ap_query().trim().to_string();
        let state = &self.maint.packs;
        let found = all_packs::search(&state.rows, &query);
        let open_all = !query.is_empty() || found.len() <= 5;
        let mut out = Vec::new();
        for (name, items) in found.iter().take(SHOWN) {
            let packs: HashSet<&str> = items.iter().map(|r| r.pack.as_str()).collect();
            let versions: HashSet<&str> = items.iter().map(|r| r.version.as_str()).filter(|v| !v.is_empty()).collect();
            let expanded = open_all || state.expanded.contains(name);
            let word = plural(packs.len() as u64, tr!("сборка"), tr!("сборки"), tr!("сборок"));
            out.push(PackRow {
                group: name.as_str().into(),
                header: true,
                expanded,
                text: format!("{name}   ·   {} {word}", packs.len()).into(),
                version: if versions.len() == 1 { versions.iter().next().copied().unwrap_or_default().into() } else { tr!("разные").into() },
                size: SharedString::new(),
                tooltip: SharedString::new(),
            });
            if !expanded {
                continue;
            }
            let mut rows = items.clone();
            rows.sort_by_key(|r| r.pack.to_lowercase());
            for r in rows {
                let text = if r.disabled { format!("{}{}", r.pack, tr!(" (выключен)")) } else { r.pack.clone() };
                out.push(PackRow {
                    group: name.as_str().into(),
                    header: false,
                    expanded: false,
                    text: text.into(),
                    version: r.version.as_str().into(),
                    size: format_size(r.size).into(),
                    tooltip: r.path.display().to_string().into(),
                });
            }
        }
        if !query.is_empty() && found.is_empty() {
            out.push(PackRow { text: tr!("Ни в одной сборке такого мода нет").into(), ..Default::default() });
        }
        ui.set_ap_rows(ModelRc::new(VecModel::from(out)));
    }

    pub fn all_packs_toggle(&mut self, group: &str) {
        let expanded = &mut self.maint.packs.expanded;
        if !expanded.remove(group) {
            expanded.insert(group.to_string());
        }
        self.all_packs_fill();
    }

    pub fn all_packs_close(&mut self) {
        self.maint.packs = PacksState::default();
        ui_of(self).set_ap_visible(false);
    }

    pub fn all_packs_link(&mut self) {
        let groups = self.maint.packs.groups.clone();
        if groups.is_empty() {
            return;
        }
        let saving = format_size(all_packs::savings(&groups));
        let text = tr!("Хранить одинаковые файлы модов на диске один раз и освободить {0}?\n\nФайлы останутся в своих папках, сборки и моды не изменятся. Если игра какой-то сборки запущена, её файлы пропустим.", saving);
        self.confirm(tr!("Освободить место"), &text, tr!("Освободить"), false, move |app| {
            ui_of(app).set_ap_can_link(false);
            std::thread::spawn(move || {
                let result = all_packs::link_all(&groups);
                post(move |app| app.all_packs_linked(result));
            });
        });
    }

    fn all_packs_linked(&mut self, (linked, freed, errors): (usize, u64, Vec<String>)) {
        self.log(&tr!("Объединено одинаковых файлов: {0}", linked));
        for e in &errors {
            self.log(e);
        }
        // Файлы на месте и не изменились, но номера файлов на диске другие — кэши сессий сбрасываем
        self.results.clear();
        self.checked_at.clear();
        if !self.maint.packs.open {
            return;
        }
        self.maint.packs.groups.clear();
        let ui = ui_of(self);
        let mut title = tr!("Освобождено {0}: объединено файлов — {1}.", format_size(freed), linked);
        if !errors.is_empty() {
            title.push_str(&tr!(" Пропущено: {0}.", errors.len()));
        }
        ui.set_ap_space_title(title.into());
        let text = if errors.is_empty() {
            tr!("Готово. Если позже обновить мод в одной сборке, у неё появится свой новый файл.").to_string()
        } else {
            errors.iter().take(5).cloned().collect::<Vec<_>>().join("\n")
        };
        ui.set_ap_space_text(text.into());
    }
}

pub fn connect(ui: &crate::AppWindow) {
    use crate::app::with_app;
    ui.on_ap_query_changed(|_| {
        with_app(|a| a.all_packs_fill());
    });
    ui.on_ap_toggle(|g| {
        with_app(|a| a.all_packs_toggle(&g));
    });
    ui.on_ap_link(|| {
        with_app(|a| a.all_packs_link());
    });
    ui.on_ap_close(|| {
        with_app(|a| a.all_packs_close());
    });
}
