//! Проверка папки mods: что стоит, что знает Modrinth, что можно обновить.
//!
//! Перенос `scanner.scan_mods`. Пока без дерева зависимостей, CurseForge, GitHub и кэша —
//! они переносятся следующими шагами (см. rust/README.md).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::content::Content;
use crate::hash;
use crate::jar;
use crate::model::{Channel, Loader, ModEntry, Status};
use crate::modrinth::{self, Client, Version};

/// Что проверять.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub game_version: String,
    pub loader: Loader,
    pub channel: Channel,
    pub content: Content,
}

impl ScanOptions {
    pub fn mods(game_version: &str, loader: Loader, channel: Channel) -> Self {
        Self { game_version: game_version.to_string(), loader, channel, content: Content::Mods }
    }
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub entries: Vec<ModEntry>,
    /// Некритичные сбои (например, не удалось получить названия проектов)
    pub warnings: Vec<String>,
}

impl ScanReport {
    pub fn updates(&self) -> impl Iterator<Item = &ModEntry> {
        self.entries.iter().filter(|e| e.can_update())
    }

    pub fn count(&self, status: Status) -> usize {
        self.entries.iter().filter(|e| e.status == status).count()
    }
}

/// Файлы модов в папке (включая выключенные), по алфавиту.
pub fn list_mod_files(mods_dir: &Path) -> Result<Vec<PathBuf>> {
    list_files(mods_dir, Content::Mods)
}

/// Файлы контента в папке (включая выключенные), по алфавиту. Нет папки — пустой список.
pub fn list_files(dir: &Path, content: Content) -> Result<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("не открывается папка {}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path())
        .filter(|p| p.file_name().map(|n| content.matches(&n.to_string_lossy())).unwrap_or(false))
        .collect();
    files.sort();
    Ok(files)
}

fn file_date(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Локальные сведения о файлах, без сети.
pub fn index_local(mods_dir: &Path, progress: &dyn Fn(&str)) -> Result<Vec<ModEntry>> {
    index_content(mods_dir, Content::Mods, progress)
}

/// Локальные сведения о файлах любого типа контента, без сети.
pub fn index_content(dir: &Path, content: Content, progress: &dyn Fn(&str)) -> Result<Vec<ModEntry>> {
    let files = list_files(dir, content)?;
    let total = files.len();
    let mut out = Vec::with_capacity(total);
    for (i, path) in files.into_iter().enumerate() {
        let file_name = path.file_name().unwrap().to_string_lossy().into_owned();
        progress(&format!("Чтение файлов {}/{}: {}", i + 1, total, file_name));
        let meta = if content == Content::Mods {
            jar::read_meta(&path)
        } else {
            let name = jar::enabled_name(&file_name);
            jar::JarMeta { name: name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string(), ..Default::default() }
        };
        let sha1 = hash::sha1(&path).with_context(|| format!("не читается {file_name}"))?;
        out.push(ModEntry {
            disabled: jar::is_disabled(&file_name),
            size: fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
            date: file_date(&path),
            file_name,
            name: meta.name,
            local_version: meta.version,
            sha1,
            project_id: meta.modrinth_id,
            slug: None,
            description: String::new(),
            client_side: String::new(),
            server_side: String::new(),
            categories: Vec::new(),
            project_updated: String::new(),
            icon_url: None,
            installed: None,
            latest: None,
            status: Status::NotChecked,
            reason: None,
            duplicate_of: None,
            path,
        });
    }
    Ok(out)
}

/// Почему установленная версия не подходит сборке. None — подходит или сведений нет.
pub fn wrong_game_reason(info: &Version, game_version: &str, loader: Loader) -> Option<String> {
    let games: Vec<&str> = info.game_versions.iter().map(String::as_str).filter(|g| !g.is_empty()).collect();
    if !game_version.is_empty() && !games.is_empty() && !games.contains(&game_version) {
        let tail = &games[games.len().saturating_sub(2)..];
        let more = if games.len() > 2 { "…" } else { "" };
        return Some(format!("сделан для Minecraft {}{more} — версии для {game_version} пока нет", tail.join(", ")));
    }
    let loaders: Vec<String> = info.loaders.iter().map(|l| l.to_ascii_lowercase()).collect();
    let known: Vec<&str> = Loader::ALL.iter().map(|l| l.as_str()).filter(|k| loaders.iter().any(|l| l == k)).collect();
    if !known.is_empty() && !known.contains(&loader.as_str()) {
        if loader == Loader::Quilt && known.contains(&"fabric") {
            return None; // Quilt запускает моды Fabric
        }
        if loader == Loader::NeoForge && known.contains(&"forge") && game_version == "1.20.1" {
            return None; // NeoForge для 1.20.1 совместим с Forge
        }
        let mut names = known.clone();
        names.sort_unstable();
        return Some(format!("сделан для {} — версии для {loader} пока нет", names.join(", ")));
    }
    None
}

/// Полная проверка: файлы → Modrinth → обновления → статусы.
pub fn scan(mods_dir: &Path, options: &ScanOptions, client: &Client, progress: &dyn Fn(&str)) -> Result<ScanReport> {
    let mut entries = index_content(mods_dir, options.content, progress)?;
    let mut report = ScanReport::default();
    if entries.is_empty() {
        return Ok(report);
    }

    progress(&format!("Запрос сведений о {} файлах с Modrinth…", entries.len()));
    let hashes: Vec<String> = entries.iter().map(|e| e.sha1.clone()).collect();
    let installed = client.versions_by_hashes(&hashes).context("Modrinth не ответил — проверьте интернет")?;
    for entry in &mut entries {
        entry.status = Status::NotFound;
        if let Some(version) = installed.get(&entry.sha1) {
            entry.project_id = Some(version.project_id.clone());
            entry.installed = Some(version.clone());
            entry.status = Status::UpToDate;
            if let Some(date) = version.date_published.get(..10) {
                entry.date = date.to_string();
            }
        }
    }

    // Несколько файлов одного проекта: основной — самый свежий, остальные — дубликаты
    let mut main_of: HashMap<String, usize> = HashMap::new();
    for (i, entry) in entries.iter().enumerate() {
        let (Some(pid), Some(info)) = (&entry.project_id, &entry.installed) else { continue };
        match main_of.get(pid) {
            Some(&j) if entries[j].installed.as_ref().unwrap().date_published >= info.date_published => {}
            _ => {
                main_of.insert(pid.clone(), i);
            }
        }
    }
    for i in 0..entries.len() {
        let Some(pid) = entries[i].installed.as_ref().map(|v| v.project_id.clone()) else { continue };
        let main = main_of[&pid];
        if main != i {
            entries[i].status = Status::Duplicate;
            entries[i].duplicate_of = Some(entries[main].file_name.clone());
        }
    }

    let main_hashes: Vec<String> = main_of.values().map(|&i| entries[i].sha1.clone()).collect();
    progress(&format!("Проверка обновлений для {} модов…", main_hashes.len()));
    let latest = match client.latest_by_hashes(
        &main_hashes,
        &options.game_version,
        &options.content.loaders(options.loader),
        options.channel.version_types(),
    ) {
        Ok(latest) => latest,
        Err(e) => {
            report.warnings.push(format!("Не удалось получить последние версии: {e:#}"));
            HashMap::new()
        }
    };

    let mut ids: Vec<String> = main_of.keys().cloned().collect();
    ids.sort();
    progress(&format!("Запрос сведений о {} проектах…", ids.len()));
    let projects = client.projects(&ids).unwrap_or_else(|e| {
        report.warnings.push(format!("Не удалось получить названия модов: {e:#}"));
        HashMap::new()
    });

    for entry in &mut entries {
        let Some(pid) = entry.project_id.clone() else { continue };
        if let Some(project) = projects.get(&pid) {
            if !project.title.is_empty() {
                entry.name = project.title.clone();
            }
            entry.icon_url = project.icon_url.clone();
            entry.slug = Some(project.slug.clone()).filter(|s| !s.is_empty());
            entry.description = project.description.clone();
            entry.client_side = project.client_side.clone();
            entry.server_side = project.server_side.clone();
            entry.categories = project.categories.clone();
            entry.project_updated = project.updated.clone();
        }
        if entry.status != Status::UpToDate {
            continue;
        }
        let candidate = latest.get(&entry.sha1);
        if modrinth::is_newer(candidate, entry.installed.as_ref()) && candidate.and_then(|v| v.primary_file()).is_some() {
            entry.latest = candidate.cloned();
            entry.status = Status::UpdateAvailable;
        } else if let Some(reason) = entry
            .installed
            .as_ref()
            .filter(|_| options.content == Content::Mods)
            .and_then(|v| wrong_game_reason(v, &options.game_version, options.loader))
        {
            entry.status = Status::WrongGame;
            entry.reason = Some(reason);
        }
    }

    entries.sort_by_key(|e| (e.name.to_lowercase(), e.file_name.to_lowercase()));
    report.entries = entries;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(games: &[&str], loaders: &[&str]) -> Version {
        Version {
            game_versions: games.iter().map(|s| s.to_string()).collect(),
            loaders: loaders.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn wrong_game_rules() {
        let v = info(&["1.21", "1.21.1", "1.21.11"], &["fabric"]);
        let reason = wrong_game_reason(&v, "26.4", Loader::Fabric).unwrap();
        assert!(reason.contains("1.21.1, 1.21.11…"), "{reason}");
        assert!(wrong_game_reason(&v, "1.21.1", Loader::Fabric).is_none());
        assert!(wrong_game_reason(&v, "1.21.1", Loader::Quilt).is_none(), "Quilt запускает моды Fabric");
        assert!(wrong_game_reason(&v, "1.21.1", Loader::Forge).is_some());
        let forge = info(&["1.20.1"], &["forge"]);
        assert!(wrong_game_reason(&forge, "1.20.1", Loader::NeoForge).is_none());
        let unknown = info(&["1.21.1"], &["datapack"]);
        assert!(wrong_game_reason(&unknown, "1.21.1", Loader::Forge).is_none());
    }

    #[test]
    fn lists_only_mod_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.jar", "a.jar.disabled", "notes.txt", "c.zip"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("folder.jar")).unwrap();
        let names: Vec<String> = list_mod_files(dir.path()).unwrap().iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a.jar.disabled", "b.jar"]);
    }
}
