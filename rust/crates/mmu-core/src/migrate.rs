//! Переход сборки на другую версию Minecraft и «Ускорить сборку» (перенос `readiness.py`, `speedup.py`
//! и `scanner.check_target_version`).
//!
//! Готовность к новой версии хранится в профиле (`extra["readiness"]`, как в Python) и проверяется не чаще
//! раза в [`CHECK_INTERVAL`].

use std::collections::HashSet;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::catalog::{latest_version, Sources};
use crate::content::Content;
use crate::model::{Channel, Loader, ModEntry};
use crate::modrinth::{Client, Project, Version};
use crate::scan::{conflict_ids, KNOWN_CONFLICTS};

/// Как часто проверять готовность к новой версии, секунд.
pub const CHECK_INTERVAL: i64 = 12 * 3600;

/// Самая свежая версия, вышедшая после `current` (список — новые первыми).
pub fn newer_release(current: &str, releases: &[String]) -> Option<String> {
    let index = releases.iter().position(|v| v == current)?;
    (index > 0).then(|| releases[0].clone())
}

/// Мод с CurseForge или GitHub: Modrinth по хешу его не знает.
fn is_external(e: &ModEntry) -> bool {
    e.project_id.as_deref().is_some_and(|p| p.starts_with("cf:") || p.starts_with("gh:"))
}

/// Для каждого мода — версия под `target` (None — версии нет или мод не опознан ни в одном каталоге).
pub fn check_target(sources: &Sources, entries: &[ModEntry], target: &str, loader: Loader, channel: Channel) -> Result<Vec<Option<Version>>> {
    let loaders = Content::Mods.loaders(loader);
    let hashes: Vec<String> = entries
        .iter()
        .filter(|e| !e.sha1.is_empty() && e.project_id.is_some() && !is_external(e))
        .map(|e| e.sha1.clone())
        .collect();
    let latest =
        if hashes.is_empty() { Default::default() } else { sources.modrinth.latest_by_hashes(&hashes, target, &loaders, channel.version_types())? };
    Ok(entries
        .iter()
        .map(|e| {
            if is_external(e) {
                let pid = e.project_id.as_deref().unwrap_or_default();
                return latest_version(sources, pid, target, &loaders, channel).ok().flatten();
            }
            if e.sha1.is_empty() || e.project_id.is_none() {
                return None;
            }
            latest.get(&e.sha1).filter(|v| v.game_versions.is_empty() || crate::compat::fits_game(target, &v.game_versions)).cloned()
        })
        .collect())
}

/// Уже стоит именно эта версия — скачивать заново не нужно.
pub fn already_fits(e: &ModEntry, version: &Version) -> bool {
    e.installed.as_ref().is_some_and(|i| !i.id.is_empty() && i.id == version.id)
}

/// Готовность сборки к новой версии игры (ключи — как в Python-версии).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Readiness {
    pub target: String,
    pub ready: usize,
    pub total: usize,
    #[serde(default)]
    pub missing: Vec<String>,
    /// Когда проверено (Unix-время, секунды)
    #[serde(default)]
    pub checked: f64,
    /// Пользователь скрыл подсказку
    #[serde(default)]
    pub dismissed: bool,
    /// Уже сказали, что готовы все моды
    #[serde(default)]
    pub notified_all: bool,
}

impl Readiness {
    pub fn new(target: &str, entries: &[ModEntry], results: &[Option<Version>], checked: f64) -> Self {
        let missing: Vec<String> = entries.iter().zip(results).filter(|(_, v)| v.is_none()).map(|(e, _)| e.name.clone()).collect();
        Self { target: target.to_string(), ready: results.len() - missing.len(), total: results.len(), missing, checked, ..Default::default() }
    }

    /// Перенимает отметки прошлой проверки, если цель та же.
    pub fn carry_over(&mut self, previous: Option<&Readiness>) {
        let same = previous.filter(|p| p.target == self.target);
        self.dismissed = same.is_some_and(|p| p.dismissed);
        self.notified_all = same.is_some_and(|p| p.notified_all);
    }

    pub fn all_ready(&self) -> bool {
        self.total > 0 && self.ready == self.total
    }
}

pub fn needs_check(saved: Option<&Readiness>, now: f64) -> bool {
    saved.is_none_or(|s| now - s.checked > CHECK_INTERVAL as f64)
}

// ---------------------------------------------------------------------- Ускорить сборку

/// Мод оптимизации, которого в сборке нет.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub why: String,
    pub icon_url: Option<String>,
}

/// Проверенные моды оптимизации Modrinth для загрузчика: (slug, чем помогает). Порядок — по пользе.
pub fn speedup_wanted(loader: Loader) -> Vec<(&'static str, &'static str)> {
    let sodium = ("sodium", tr!("новый движок отрисовки — главный прирост FPS"));
    let lithium = ("lithium", tr!("ускоряет физику, мобов и мир — меньше лагов на сервере и в одиночной игре"));
    let common = [
        ("ferrite-core", tr!("заметно меньше расход памяти")),
        ("modernfix", tr!("быстрее запуск игры и меньше памяти в больших сборках")),
        ("entityculling", tr!("не рисует мобов и сундуки за стенами")),
        ("immediatelyfast", tr!("ускоряет отрисовку интерфейса, текста и предметов")),
    ];
    let moreculling = ("moreculling", tr!("не рисует скрытые блоки и листву"));
    let dynamic_fps = ("dynamic-fps", tr!("снижает FPS, когда окно свёрнуто, — компьютер не греется зря"));
    let ebe = ("ebe", tr!("быстрее отрисовка сундуков, табличек и кроватей"));
    let bad = ("badoptimizations", tr!("мелкие оптимизации отрисовки"));
    match loader {
        Loader::Fabric | Loader::Quilt => [&[sodium, lithium][..], &common, &[moreculling, dynamic_fps, ebe, bad]].concat(),
        Loader::NeoForge => [&[sodium, lithium][..], &common, &[dynamic_fps, bad]].concat(),
        Loader::Forge => {
            [&[("embeddium", tr!("движок отрисовки на основе Sodium — главный прирост FPS"))][..], &common, &[dynamic_fps, bad]].concat()
        }
    }
}

fn name_key(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Что из `wanted` предложить: проект найден, ещё не стоит и не конфликтует с установленным.
pub fn speedup_filter(wanted: &[(&str, &str)], projects: &[Project], entries: &[ModEntry]) -> Vec<Candidate> {
    let active: Vec<&ModEntry> = entries.iter().filter(|e| e.has_file() && !e.disabled).collect();
    let mut installed: HashSet<String> = HashSet::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut present: HashSet<&str> = HashSet::new();
    for e in &active {
        installed.extend(e.project_id.iter().chain(e.slug.iter()).map(|s| s.to_lowercase()));
        names.insert(name_key(&e.name));
        present.extend(conflict_ids(e));
    }
    wanted
        .iter()
        .filter_map(|(slug, why)| {
            let project = projects.iter().find(|p| p.slug == *slug)?;
            let stands = installed.contains(*slug) || installed.contains(&project.id.to_lowercase()) || names.contains(&name_key(&project.title));
            let clashes = KNOWN_CONFLICTS.iter().any(|(a, b)| (a == slug && present.contains(b)) || (b == slug && present.contains(a)));
            (!stands && !clashes).then(|| Candidate {
                project_id: project.id.clone(),
                slug: slug.to_string(),
                title: if project.title.is_empty() { slug.to_string() } else { project.title.clone() },
                why: why.to_string(),
                icon_url: project.icon_url.clone(),
            })
        })
        .collect()
}

/// Моды оптимизации с версией для этой игры и загрузчика, которых в сборке ещё нет.
pub fn speedup_candidates(client: &Client, game_version: &str, loader: Loader, entries: &[ModEntry]) -> Result<Vec<Candidate>> {
    let wanted = speedup_wanted(loader);
    let slugs: Vec<String> = wanted.iter().map(|(s, _)| s.to_string()).collect();
    let projects: Vec<Project> = client.projects(&slugs)?.into_values().collect();
    let found = speedup_filter(&wanted, &projects, entries);
    let loaders = [loader.as_str()];
    let ok: Vec<bool> = std::thread::scope(|scope| {
        let jobs: Vec<_> = found
            .iter()
            .map(|c| scope.spawn(|| client.project_versions(&c.project_id, game_version, &loaders).is_ok_and(|v| !v.is_empty())))
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap_or(false)).collect()
    });
    let chosen: Vec<Candidate> = found.into_iter().zip(ok).filter(|(_, ok)| *ok).map(|(c, _)| c).collect();
    // Sodium и Embeddium — одно и то же: если предлагаем один, второй не нужен
    let sodium = chosen.iter().any(|c| c.slug == "sodium");
    Ok(chosen.into_iter().filter(|c| !(sodium && c.slug == "embeddium")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str, slug: Option<&str>) -> ModEntry {
        ModEntry {
            name: name.into(),
            file_name: format!("{name}.jar"),
            path: PathBuf::from(format!("{name}.jar")),
            project_id: slug.map(|s| format!("id-{s}")),
            slug: slug.map(str::to_string),
            ..Default::default()
        }
    }

    fn project(slug: &str, title: &str) -> Project {
        Project { id: format!("id-{slug}"), slug: slug.into(), title: title.into(), ..Default::default() }
    }

    #[test]
    fn newer_release_only_after_current() {
        let list: Vec<String> = ["1.21.4", "1.21.3", "1.21.1"].iter().map(|s| s.to_string()).collect();
        assert_eq!(newer_release("1.21.1", &list).as_deref(), Some("1.21.4"));
        assert_eq!(newer_release("1.21.4", &list), None);
        assert_eq!(newer_release("24w10a", &list), None);
        let tag = |v: &str, t: &str, d: &str| crate::modrinth::GameVersion { version: v.into(), version_type: t.into(), date: d.into() };
        let all = [tag("1.21.3", "release", "2024-10"), tag("24w45a", "snapshot", "2024-11"), tag("1.21.4", "release", "2024-12")];
        assert_eq!(crate::modrinth::releases(&all), ["1.21.4", "1.21.3"]);
    }

    #[test]
    fn readiness_counts_and_carries_marks() {
        let entries = [entry("A", Some("a")), entry("B", Some("b"))];
        let results = [Some(Version::default()), None];
        let mut r = Readiness::new("1.21.4", &entries, &results, 100.0);
        assert_eq!((r.ready, r.total, r.missing.clone()), (1, 2, vec!["B".to_string()]));
        assert!(!r.all_ready());
        let old = Readiness { target: "1.21.4".into(), dismissed: true, ..Default::default() };
        r.carry_over(Some(&old));
        assert!(r.dismissed);
        r.carry_over(Some(&Readiness { target: "1.21.5".into(), dismissed: true, ..Default::default() }));
        assert!(!r.dismissed);
        assert!(needs_check(None, 0.0));
        assert!(!needs_check(Some(&r), 100.0 + 3600.0));
        assert!(needs_check(Some(&r), 100.0 + 13.0 * 3600.0));
    }

    /// Живой Modrinth: справочник версий и подбор модов оптимизации (`cargo test -- --ignored`).
    #[test]
    #[ignore]
    fn live_releases_and_speedup() {
        let client = Client::default();
        let releases = crate::modrinth::releases(&client.game_versions().unwrap());
        assert!(releases.iter().any(|v| v == "1.21.1"));
        assert_eq!(newer_release("1.21.1", &releases).as_deref(), releases.first().map(String::as_str));
        let found = speedup_candidates(&client, "1.21.1", Loader::Fabric, &[entry("Sodium", Some("sodium"))]).unwrap();
        assert!(found.iter().any(|c| c.slug == "lithium"), "{found:?}");
        assert!(!found.iter().any(|c| c.slug == "sodium"));
    }

    #[test]
    fn speedup_skips_installed_and_conflicting() {
        let wanted = speedup_wanted(Loader::Fabric);
        let projects = [project("sodium", "Sodium"), project("lithium", "Lithium"), project("ferrite-core", "FerriteCore")];
        // Lithium уже стоит (по названию), Sodium конфликтует с OptiFine
        let entries = [entry("Lithium", None), entry("OptiFine", None)];
        let found = speedup_filter(&wanted, &projects, &entries);
        assert_eq!(found.iter().map(|c| c.slug.as_str()).collect::<Vec<_>>(), ["ferrite-core"]);
        // Выключенный мод не считается установленным
        let mut off = entry("Lithium", Some("lithium"));
        off.disabled = true;
        let found = speedup_filter(&wanted, &projects, &[off]);
        assert_eq!(found.len(), 3);
        assert!(speedup_wanted(Loader::Forge).iter().any(|(s, _)| *s == "embeddium"));
        assert!(!speedup_wanted(Loader::Forge).iter().any(|(s, _)| *s == "sodium"));
    }
}
