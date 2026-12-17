//! Каталог: подбор версии под сборку и установка с обязательными зависимостями
//! (перенос `scanner.resolve_project_install` и установки из `window/catalog.py`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::Result;

use crate::content::Content;
use crate::curseforge;
use crate::install::{self, Outcome};
use crate::model::{Channel, Loader, ModEntry, Status};
use crate::modrinth::{Client, Project, Version};
use crate::transaction::Transaction;

/// Источник проектов: Modrinth, CurseForge или оба сразу ([`Sources`] выбирает по id проекта).
pub trait Source: Sync {
    fn versions(&self, project_id: &str, game_version: &str, loaders: &[&str]) -> Result<Vec<Version>>;
    fn projects(&self, ids: &[String]) -> Result<HashMap<String, Project>>;
}

impl Source for Client {
    fn versions(&self, project_id: &str, game_version: &str, loaders: &[&str]) -> Result<Vec<Version>> {
        self.project_versions(project_id, game_version, loaders)
    }
    fn projects(&self, ids: &[String]) -> Result<HashMap<String, Project>> {
        Client::projects(self, ids)
    }
}

impl Source for curseforge::Client {
    fn versions(&self, project_id: &str, game_version: &str, loaders: &[&str]) -> Result<Vec<Version>> {
        let loader = loaders.iter().copied().find(|l| curseforge::loader_type(l).is_some()).unwrap_or("");
        self.project_versions(project_id, game_version, loader)
    }
    fn projects(&self, ids: &[String]) -> Result<HashMap<String, Project>> {
        curseforge::Client::projects(self, ids)
    }
}

/// Modrinth и CurseForge вместе: проект «cf:…» спрашивается у CurseForge, остальные — у Modrinth.
#[derive(Default)]
pub struct Sources {
    pub modrinth: Client,
    pub curseforge: curseforge::Client,
}

impl Source for Sources {
    fn versions(&self, project_id: &str, game_version: &str, loaders: &[&str]) -> Result<Vec<Version>> {
        if crate::github::is_github(project_id) {
            crate::github::project_versions(self.modrinth.agent(), project_id, game_version, loaders)
        } else if curseforge::is_curseforge(project_id) {
            self.curseforge.versions(project_id, game_version, loaders)
        } else {
            self.modrinth.versions(project_id, game_version, loaders)
        }
    }
    fn projects(&self, ids: &[String]) -> Result<HashMap<String, Project>> {
        let (gh, ids): (Vec<String>, Vec<String>) = ids.iter().cloned().partition(|i| crate::github::is_github(i));
        let (cf, mr): (Vec<String>, Vec<String>) = ids.into_iter().partition(|i| curseforge::is_curseforge(i));
        let mut out = if mr.is_empty() { HashMap::new() } else { self.modrinth.projects(&mr)? };
        out.extend(gh.iter().map(|id| (id.clone(), crate::github::project(id))));
        if !cf.is_empty() && self.curseforge.available() {
            out.extend(self.curseforge.projects(&cf)?);
        }
        Ok(out)
    }
}

/// Последняя версия проекта в канале для игры и загрузчика.
pub fn latest_version(
    client: &dyn Source,
    project_id: &str,
    game_version: &str,
    loaders: &[&str],
    channel: Channel,
) -> Result<Option<Version>> {
    let versions = client.versions(project_id, game_version, loaders)?;
    let types = channel.version_types();
    Ok(versions.into_iter().find(|v| types.contains(&v.version_type.as_str()) || v.version_type.is_empty()))
}

/// Подходит ли зависимость этому загрузчику (у проекта нет загрузчиков или среди них нужный).
pub fn dependency_applies(project: Option<&Project>, loader: Loader) -> bool {
    let Some(project) = project else { return true };
    let loaders: Vec<&str> = project.loaders.iter().map(String::as_str).collect();
    let known = ["fabric", "quilt", "forge", "neoforge"];
    if !loaders.iter().any(|l| known.contains(l)) {
        return true;
    }
    loaders.contains(&loader.as_str()) || (loader == Loader::Quilt && loaders.contains(&"fabric"))
}

/// Что поставить: проект и его обязательные зависимости, которых ещё нет. Первая запись — сам проект.
/// Пустой список — совместимой версии нет.
pub struct Plan {
    pub items: Vec<(String, Version)>,
    /// Зависимости без совместимой версии
    pub missing: Vec<String>,
}

pub fn resolve(
    client: &dyn Source,
    project_id: &str,
    game_version: &str,
    loader: Loader,
    channel: Channel,
    content: Content,
    installed: &HashSet<String>,
) -> Result<Plan> {
    let loaders = content.loaders(loader);
    let mut seen: HashSet<String> = installed.clone();
    let mut queue = VecDeque::from([(project_id.to_string(), 0usize)]);
    let mut items: Vec<(String, Version)> = Vec::new();
    let mut missing = Vec::new();
    while let Some((pid, depth)) = queue.pop_front() {
        if seen.contains(&pid) && pid != project_id {
            continue;
        }
        seen.insert(pid.clone());
        let Some(version) = latest_version(client, &pid, game_version, &loaders, channel)? else {
            if pid == project_id {
                return Ok(Plan { items: Vec::new(), missing });
            }
            missing.push(pid);
            continue;
        };
        if depth < 3 && content.has_dependencies() {
            let deps: Vec<String> = version
                .dependencies
                .iter()
                .filter(|d| d.dependency_type == "required")
                .filter_map(|d| d.project_id.clone())
                .filter(|d| !seen.contains(d))
                .collect();
            let projects = if deps.is_empty() { Default::default() } else { client.projects(&deps).unwrap_or_default() };
            for dep in deps {
                if dependency_applies(projects.get(&dep), loader) {
                    queue.push_back((dep, depth + 1));
                }
            }
        }
        items.push((pid, version));
    }
    Ok(Plan { items, missing })
}

/// Названия проектов для плана (для подтверждения и уведомлений).
pub fn titles(client: &dyn Source, plan: &Plan) -> Vec<String> {
    let ids: Vec<String> = plan.items.iter().map(|(p, _)| p.clone()).collect();
    let projects = client.projects(&ids).unwrap_or_default();
    ids.iter().map(|id| projects.get(id).map(|p| p.title.clone()).unwrap_or_else(|| id.clone())).collect()
}

/// Ставит версии в папку одной операцией «установка» (её можно откатить).
pub fn install(
    agent: &ureq::Agent,
    items: &[(String, Version)],
    names: &[String],
    dir: &Path,
    progress: &(dyn Fn(usize, usize, &str) + Sync),
    cancelled: &AtomicBool,
) -> Vec<Outcome> {
    let _ = std::fs::create_dir_all(dir);
    let entries: Vec<ModEntry> = items
        .iter()
        .enumerate()
        .map(|(i, (pid, v))| ModEntry {
            name: names.get(i).cloned().unwrap_or_else(|| pid.clone()),
            project_id: Some(pid.clone()),
            path: PathBuf::new(),
            latest: Some(v.clone()),
            status: Status::UpdateAvailable,
            ..Default::default()
        })
        .collect();
    let refs: Vec<&ModEntry> = entries.iter().collect();
    let mut tx = Transaction::new(dir, "install");
    install::update_all(agent, &refs, dir, &mut tx, progress, cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modrinth::{search_facets, SearchQuery};

    #[test]
    fn facets() {
        let q = SearchQuery {
            project_type: "mod",
            game_version: Some("1.21.1"),
            loaders: vec!["fabric"],
            categories: vec!["optimization", "utility"],
            ..Default::default()
        };
        assert_eq!(
            search_facets(&q),
            r#"[["project_type:mod"],["versions:1.21.1"],["categories:fabric"],["categories:optimization"],["categories:utility"]]"#
        );
    }

    #[test]
    fn dependency_loader_rules() {
        let p = |loaders: &[&str]| Project { loaders: loaders.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        assert!(dependency_applies(None, Loader::Forge));
        assert!(dependency_applies(Some(&p(&["fabric"])), Loader::Fabric));
        assert!(!dependency_applies(Some(&p(&["fabric"])), Loader::Forge));
        assert!(dependency_applies(Some(&p(&["fabric"])), Loader::Quilt));
        assert!(dependency_applies(Some(&p(&["datapack"])), Loader::Forge));
    }
}
