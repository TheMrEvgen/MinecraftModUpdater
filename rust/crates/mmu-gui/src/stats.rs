//! Страница «Статистика»: числа по текущему списку, щелчки ведут в список модов или в каталог.

use mmu_core::tr;
use mmu_core::stats::{self, Run};
use mmu_core::view::{self, Category};
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{ui_of, with_app, App};
use crate::{AbandonedItem, AppWindow, BarItem, LaunchBar, StatsData};

const MAX_RUNS: usize = 25;

fn bars(items: Vec<(String, u64, String, String)>) -> ModelRc<BarItem> {
    let top = items.iter().map(|i| i.1).max().unwrap_or(0).max(1) as f32;
    ModelRc::new(VecModel::from(
        items
            .into_iter()
            .map(|(title, value, text, key)| BarItem {
                title: title.into(),
                value: value as f32 / top,
                text: text.into(),
                key: key.into(),
            })
            .collect::<Vec<_>>(),
    ))
}

fn age_text(days: i64) -> String {
    let (years, months) = (days / 365, days % 365 / 30);
    match (years, months) {
        (0, m) => tr!("{0} мес. назад", m),
        (y, 0) => tr!("{0} г. назад", y),
        (y, m) => tr!("{0} г. {1} мес. назад", y, m),
    }
}

fn run_tip(run: &Run) -> String {
    let when = chrono::DateTime::from_timestamp(run.start as i64, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%d.%m %H:%M").to_string())
        .unwrap_or_default();
    let what = if run.crashed {
        tr!("вылет").to_string()
    } else if let Some(load) = run.load {
        tr!("загрузка {0} с", format!("{:.0}", load))
    } else {
        tr!("закрыта до главного меню").to_string()
    };
    format!("{when} — {what}")
}

impl App {
    pub fn refresh_stats(&self) {
        let ui = ui_of(self);
        let personal = self.personal();
        let s = stats::build(&self.entries, &personal, chrono::Utc::now(), 10);
        let profile = self.config.profile();
        let runs = stats::runs_from(profile.extra.get("launches"));
        let launch = stats::launch_stats(&runs);
        let launch_summary = if launch.runs == 0 {
            tr!("Запусков пока не было — нажмите «Играть» или запустите сборку в лаунчере.").to_string()
        } else {
            let mut parts = vec![tr!("Запусков: {0}", launch.runs), tr!("вылетов: {0}", launch.crashes)];
            if let (Some(avg), Some(last)) = (launch.average_load, launch.last_load) {
                parts.push(tr!("загрузка в среднем {0} с (последняя {1} с)", format!("{:.0}", avg), format!("{:.0}", last)));
            }
            parts.join(" · ")
        };
        ui.set_stats(StatsData {
            has_data: s.count > 0,
            subtitle: tr!("Сборка «{0}». Данные о категориях, стороне и датах — с Modrinth (появляются после проверки обновлений).", self.config.current_profile)
            .into(),
            count: s.count.to_string().into(),
            count_caption: tr!("модов в сборке · {0} библиотек", s.libraries).into(),
            size: view::format_size(s.total_size).into(),
            update: if s.update_size > 0 { view::format_size(s.update_size) } else { "0".into() }.into(),
            disabled: s.disabled.to_string().into(),
            abandoned: s.abandoned.len().to_string().into(),
            launch_summary: launch_summary.into(),
        });
        ui.set_stats_categories(bars(
            s.by_category
                .iter()
                .take(10)
                .map(|(title, count, size)| (title.clone(), *size, format!("{} · {count}", view::format_size(*size)), format!("tag:\"{title}\"")))
                .collect(),
        ));
        ui.set_stats_heaviest(bars(
            s.heaviest
                .iter()
                .map(|&i| {
                    let e = &self.entries[i];
                    (e.name.clone(), e.size, view::format_size(e.size), e.file_name.clone())
                })
                .collect(),
        ));
        ui.set_stats_sides(bars(
            s.sides.iter().map(|(title, query, n)| (title.to_string(), *n as u64, n.to_string(), query.to_string())).collect(),
        ));
        ui.set_stats_abandoned(ModelRc::new(VecModel::from(
            s.abandoned
                .iter()
                .take(8)
                .map(|&(i, days)| AbandonedItem {
                    name: self.entries[i].name.as_str().into(),
                    age: age_text(days).into(),
                    key: self.entries[i].file_name.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
        let recent = &runs[runs.len().saturating_sub(MAX_RUNS)..];
        let top = recent.iter().filter_map(|r| r.load).fold(1.0_f64, f64::max);
        ui.set_stats_launches(ModelRc::new(VecModel::from(
            recent
                .iter()
                .map(|r| LaunchBar {
                    value: (r.load.unwrap_or(0.0) / top) as f32,
                    kind: if r.crashed { 1 } else if r.load.is_some() { 0 } else { 2 },
                    tip: run_tip(r).into(),
                })
                .collect::<Vec<_>>(),
        )));
    }

    /// Показать в списке модов то, что подходит под запрос (щелчок по графику).
    pub fn stats_filter(&mut self, query: &str) {
        let ui = ui_of(self);
        self.category = Category::All;
        self.tag = None;
        self.query = query.to_string();
        ui.set_category(0);
        ui.set_tag_index(0);
        ui.set_query(query.into());
        ui.set_page(0);
        self.refresh_rows();
    }

    /// Открыть мод в списке с панелью подробностей.
    pub fn stats_open_mod(&mut self, file: &str) {
        let ui = ui_of(self);
        self.category = Category::All;
        self.tag = None;
        self.query.clear();
        ui.set_category(0);
        ui.set_tag_index(0);
        ui.set_query(SharedString::new());
        ui.set_page(0);
        self.selected = Some(file.to_string());
        self.refresh_rows();
    }

    /// «Замена» заброшенного мода: каталог с проектами тех же категорий, популярные сверху.
    pub fn stats_replace(&mut self, file: &str) {
        let Some(e) = self.entries.iter().find(|e| e.file_name == file) else { return };
        let category = e.categories.iter().find(|c| !view::is_loader_category(c)).cloned();
        let query = if category.is_some() { String::new() } else { e.name.clone() };
        let content = mmu_core::Content::ALL.iter().position(|c| *c == self.content).unwrap_or(0);
        self.catalog_search_like(content, query, category);
    }
}

pub fn connect(ui: &AppWindow) {
    ui.on_stats_filter(|q| { with_app(|a| a.stats_filter(&q)); });
    ui.on_stats_open_mod(|k| { with_app(|a| a.stats_open_mod(&k)); });
    ui.on_stats_replace(|k| { with_app(|a| a.stats_replace(&k)); });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        assert_eq!(age_text(400), "1 г. 1 мес. назад");
        assert_eq!(age_text(730), "2 г. назад");
        assert_eq!(age_text(100), "3 мес. назад");
    }
}
