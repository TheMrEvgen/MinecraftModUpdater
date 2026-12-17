//! Статистика сборки для страницы «Статистика» (как `stats.py` и `launch_history.stats` в Python-версии).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::view::{entry_tags, Personal};
use crate::ModEntry;

/// Мод «давно не обновлялся», если автор не выпускал версий дольше этого срока.
pub const ABANDONED_DAYS: i64 = 365;

/// Стороны в порядке Python-версии: (ключ метки, подпись, запрос для поиска в списке модов).
const SIDES: [(&str, &str, &str); 5] = [
    ("side:client", "Только клиент", "side:client"),
    ("side:server", "Только сервер", "side:server"),
    ("side:both", "Клиент и сервер", "side:both"),
    ("side:any", "Клиент или сервер", "side:any"),
    ("unknown", "Неизвестно", ""),
];

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Stats {
    pub count: usize,
    pub enabled: usize,
    pub disabled: usize,
    pub total_size: u64,
    /// Сколько скачается при обновлении всех модов (кроме закреплённых)
    pub update_size: u64,
    pub libraries: usize,
    /// (категория, число модов, суммарный размер) — по убыванию размера
    pub by_category: Vec<(String, usize, u64)>,
    /// Индексы самых тяжёлых модов в исходном списке
    pub heaviest: Vec<usize>,
    /// (подпись, запрос для поиска, число модов) — по убыванию числа
    pub sides: Vec<(&'static str, &'static str, usize)>,
    /// (индекс мода, дней без обновлений) — самые старые первыми
    pub abandoned: Vec<(usize, i64)>,
}

/// Сколько полных дней прошло с даты ISO 8601.
pub fn days_since(iso: &str, now: DateTime<Utc>) -> Option<i64> {
    if iso.is_empty() {
        return None;
    }
    let then = DateTime::parse_from_rfc3339(iso).ok()?;
    Some((now - then.with_timezone(&Utc)).num_days())
}

fn side_key(e: &ModEntry) -> &'static str {
    match (e.client_side.as_str(), e.server_side.as_str()) {
        ("", _) | (_, "") => "unknown",
        (_, "unsupported") => "side:client",
        ("unsupported", _) => "side:server",
        ("required", "required") => "side:both",
        _ => "side:any",
    }
}

pub fn build(entries: &[ModEntry], personal: &Personal, now: DateTime<Utc>, top: usize) -> Stats {
    let mut by_category: HashMap<String, (usize, u64)> = HashMap::new();
    let mut sides: HashMap<&'static str, usize> = HashMap::new();
    let mut abandoned = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let mut cats: Vec<String> =
            entry_tags(e, personal).into_iter().filter(|(k, _)| k.starts_with("cat:")).map(|(_, t)| t).collect();
        if cats.is_empty() {
            cats.push(tr!("без категории").to_string());
        }
        for title in cats {
            let slot = by_category.entry(title).or_default();
            slot.0 += 1;
            slot.1 += e.size;
        }
        *sides.entry(side_key(e)).or_default() += 1;
        if let Some(age) = days_since(&e.project_updated, now) {
            if age > ABANDONED_DAYS {
                abandoned.push((i, age));
            }
        }
    }
    abandoned.sort_by_key(|&(_, age)| std::cmp::Reverse(age));

    let mut by_category: Vec<(String, usize, u64)> = by_category.into_iter().map(|(t, (c, s))| (t, c, s)).collect();
    by_category.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let mut heaviest: Vec<usize> = (0..entries.len()).collect();
    heaviest.sort_by_key(|&i| std::cmp::Reverse(entries[i].size));
    heaviest.truncate(top);

    let mut sides: Vec<(&'static str, &'static str, usize)> = SIDES
        .iter()
        .filter_map(|(key, title, query)| sides.get(key).map(|&n| (crate::i18n::tr(title), *query, n)))
        .collect();
    sides.sort_by_key(|s| std::cmp::Reverse(s.2));

    Stats {
        count: entries.len(),
        enabled: entries.iter().filter(|e| !e.disabled).count(),
        disabled: entries.iter().filter(|e| e.disabled).count(),
        total_size: entries.iter().map(|e| e.size).sum(),
        update_size: entries
            .iter()
            .filter(|e| e.can_update() && !personal.is_pinned(e))
            .filter_map(|e| e.latest.as_ref()?.primary_file().map(|f| f.size))
            .sum(),
        libraries: entries.iter().filter(|e| e.categories.iter().any(|c| c == "library")).count(),
        by_category,
        heaviest,
        sides,
        abandoned,
    }
}

/// Запуск игры из истории сборки (`profile["launches"]` в config.json).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Run {
    /// Время запуска, секунды Unix
    pub start: f64,
    /// Дошла до главного меню
    pub menu: bool,
    pub crashed: bool,
    /// Секунды до главного меню
    pub load: Option<f64>,
}

impl Run {
    pub fn ok(&self) -> bool {
        self.menu && !self.crashed
    }
}

pub fn runs_from(value: Option<&Value>) -> Vec<Run> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|r| Run {
                    start: r["start"].as_f64().unwrap_or(0.0),
                    menu: r["menu"].as_bool().unwrap_or(false),
                    crashed: r["crashed"].as_bool().unwrap_or(false),
                    load: r["load"].as_f64().filter(|l| *l > 0.0),
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchStats {
    pub runs: usize,
    pub crashes: usize,
    /// Средняя загрузка за последние 10 удачных запусков
    pub average_load: Option<f64>,
    pub last_load: Option<f64>,
}

pub fn launch_stats(runs: &[Run]) -> LaunchStats {
    let loads: Vec<f64> = runs.iter().filter(|r| r.ok()).filter_map(|r| r.load).collect();
    let recent = &loads[loads.len().saturating_sub(10)..];
    LaunchStats {
        runs: runs.len(),
        crashes: runs.iter().filter(|r| r.crashed).count(),
        average_load: (!recent.is_empty()).then(|| recent.iter().sum::<f64>() / recent.len() as f64),
        last_load: loads.last().copied(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64, cats: &[&str], client: &str, server: &str, updated: &str) -> ModEntry {
        ModEntry {
            file_name: format!("{name}.jar"),
            name: name.into(),
            size,
            categories: cats.iter().map(|c| c.to_string()).collect(),
            client_side: client.into(),
            server_side: server.into(),
            project_updated: updated.into(),
            ..Default::default()
        }
    }

    #[test]
    fn builds_stats() {
        let now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00Z").unwrap().with_timezone(&Utc);
        let entries = vec![
            entry("a", 300, &["optimization", "fabric"], "required", "unsupported", "2026-05-01T10:00:00.123Z"),
            entry("b", 100, &["library"], "required", "required", "2024-01-01T00:00:00Z"),
            entry("c", 200, &[], "", "", ""),
        ];
        let s = build(&entries, &Personal::default(), now, 2);
        assert_eq!((s.count, s.total_size, s.libraries), (3, 600, 1));
        assert_eq!(s.heaviest, vec![0, 2]);
        assert_eq!(s.by_category[0].0, "оптимизация");
        assert!(s.by_category.iter().any(|(t, n, size)| t == "без категории" && *n == 1 && *size == 200));
        assert_eq!(s.abandoned.len(), 1);
        assert_eq!(s.abandoned[0].0, 1);
        assert_eq!(s.sides.len(), 3);
    }

    #[test]
    fn launches() {
        let value: Value = serde_json::json!([
            {"start": 1.0, "menu": true, "crashed": false, "load": 40.0},
            {"start": 2.0, "menu": false, "crashed": true, "load": null},
            {"start": 3.0, "menu": true, "crashed": false, "load": 20.0},
        ]);
        let runs = runs_from(Some(&value));
        let st = launch_stats(&runs);
        assert_eq!((st.runs, st.crashes), (3, 1));
        assert_eq!(st.average_load, Some(30.0));
        assert_eq!(st.last_load, Some(20.0));
    }
}
