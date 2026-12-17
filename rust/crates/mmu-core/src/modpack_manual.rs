//! Файлы сборки CurseForge, которые автор разрешает скачивать только с сайта (перенос `manual_files.py`).
//!
//! CurseForge не отдаёт программам ссылку на такие файлы — обходить это нельзя. Но:
//! * тот же самый файл (совпала SHA-1) часто лежит и на Modrinth, где скачивание разрешено, — его программа
//!   качает оттуда сама ([`resolve_manual`]);
//! * если на Modrinth есть только похожий файл (тот же мод для той же версии игры и загрузчика), пользователь решает
//!   сам: скачать его с Modrinth или оригинал с сайта CurseForge ([`Substitute`] с `exact = false`);
//! * скачанное браузером программа находит в папке «Загрузки» — по имени или, если браузер переименовал файл,
//!   по размеру и контрольной сумме — и кладёт в сборку ([`pick_downloads`]).
//!
//! Замена с Modrinth запоминается в состоянии сборки (`substitutes`): проверка сборки считает такой файл на месте.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::modpack::{self, load_state, safe_relative, state_path, PackFile, PackPlan};
use crate::modpack_maint::on_disk;
use crate::modrinth::{Client, SearchQuery};

/// Браузер ещё качает
const PARTIAL: [&str; 5] = [".crdownload", ".part", ".tmp", ".download", ".opdownload"];

/// Файл с Modrinth вместо файла «только с сайта».
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Substitute {
    /// Тот же файл байт в байт (совпала SHA-1) — качаем сами
    pub exact: bool,
    pub url: String,
    pub filename: String,
    pub hashes: HashMap<String, String>,
    pub size: u64,
    /// Название проекта и номер версии на Modrinth
    pub title: String,
    pub version: String,
    pub page_url: String,
}

fn norm(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn project_type(path: &str) -> Option<&'static str> {
    match path.split('/').next()? {
        "mods" => Some("mod"),
        "resourcepacks" => Some("resourcepack"),
        "shaderpacks" => Some("shader"),
        "datapacks" => Some("datapack"),
        _ => None,
    }
}

/// Тот же самый файл на Modrinth (по SHA-1): путь в сборке → замена.
fn exact(client: &Client, items: &[&PackFile]) -> Result<HashMap<String, Substitute>> {
    let by_sha: HashMap<String, &PackFile> =
        items.iter().filter_map(|f| f.hashes.get("sha1").map(|h| (h.to_lowercase(), *f))).collect();
    if by_sha.is_empty() {
        return Ok(HashMap::new());
    }
    let hashes: Vec<String> = by_sha.keys().cloned().collect();
    let found = client.versions_by_hashes(&hashes)?;
    let mut out = HashMap::new();
    for (sha, version) in found {
        let Some(item) = by_sha.get(&sha.to_lowercase()) else { continue };
        let Some(file) = version.files.iter().find(|f| f.hashes.get("sha1").is_some_and(|h| h.eq_ignore_ascii_case(&sha))) else { continue };
        if file.url.is_empty() {
            continue;
        }
        out.insert(
            item.path.clone(),
            Substitute {
                exact: true,
                url: file.url.clone(),
                filename: file.filename.clone(),
                hashes: file.hashes.clone(),
                size: file.size,
                title: String::new(),
                version: version.version_number.clone(),
                page_url: format!("https://modrinth.com/project/{}", version.project_id),
            },
        );
    }
    Ok(out)
}

/// Тот же проект на Modrinth (по названию) с версией для этой игры и загрузчика. Только точное совпадение имени.
fn similar(client: &Client, item: &PackFile, game_version: &str, loader: Option<&str>) -> Option<Substitute> {
    let project_type = project_type(&item.path)?;
    if item.name.is_empty() || game_version.is_empty() {
        return None;
    }
    let q = SearchQuery { query: &item.name, project_type, game_version: Some(game_version), limit: 5, index: "relevance", ..Default::default() };
    let wanted = norm(&item.name);
    let hit = client.search(&q).ok()?.hits.into_iter().find(|h| norm(&h.title) == wanted)?;
    let loaders: Vec<&str> = match project_type {
        "mod" => loader.into_iter().collect(),
        "resourcepack" => vec!["minecraft"],
        "datapack" => vec!["datapack"],
        _ => vec![],
    };
    let version = client.project_versions(&hit.project_id, game_version, &loaders).ok()?.into_iter().next()?;
    let file = version.primary_file()?.clone();
    if file.url.is_empty() {
        return None;
    }
    let slug = if hit.slug.is_empty() { hit.project_id.clone() } else { hit.slug.clone() };
    Some(Substitute {
        exact: false,
        url: file.url,
        filename: file.filename,
        hashes: file.hashes,
        size: file.size,
        title: hit.title,
        version: version.version_number,
        page_url: format!("https://modrinth.com/{project_type}/{slug}"),
    })
}

/// Замены на Modrinth для файлов «только с сайта»: путь в сборке → замена. Ошибки сети — без замены.
pub fn find_substitutes(client: &Client, items: &[&PackFile], game_version: &str, loader: Option<&str>) -> HashMap<String, Substitute> {
    if items.is_empty() {
        return HashMap::new();
    }
    let mut out = exact(client, items).unwrap_or_default();
    for item in items {
        if out.contains_key(&item.path) {
            continue;
        }
        if let Some(sub) = similar(client, item, game_version, loader) {
            out.insert(item.path.clone(), sub);
        }
    }
    out
}

/// Файлы «только с сайта», которые точно такими же лежат на Modrinth, получают ссылку оттуда и качаются как
/// обычные. Похожие — в `plan.substitutes` (выбирает пользователь). Возвращает, сколько стало можно скачать.
pub fn resolve_manual(client: &Client, plan: &mut PackPlan) -> usize {
    let manual: Vec<PackFile> = plan.files.iter().filter(|f| f.url.is_none()).cloned().collect();
    let refs: Vec<&PackFile> = manual.iter().collect();
    let found = find_substitutes(client, &refs, plan.game_version.as_deref().unwrap_or(""), plan.loader.as_deref());
    let mut count = 0;
    for item in plan.files.iter_mut().filter(|f| f.url.is_none()) {
        if let Some(sub) = found.get(&item.path).filter(|s| s.exact) {
            item.url = Some(sub.url.clone());
            for (k, v) in &sub.hashes {
                item.hashes.entry(k.clone()).or_insert_with(|| v.clone()); // SHA-1 та же; SHA-512 от Modrinth — строже
            }
            if item.size == 0 {
                item.size = sub.size;
            }
            count += 1;
        }
    }
    plan.substitutes = found.into_iter().filter(|(_, s)| !s.exact).collect();
    plan.from_modrinth = count;
    count
}

// --- Папка «Загрузки» ---

/// Папка «Загрузки»: настоящая из Windows (её часто переносят на другой диск), иначе ~/Downloads.
pub fn downloads_folder() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    #[cfg(windows)]
    if let Some(folder) = known_downloads(&home) {
        if folder.is_dir() {
            return folder;
        }
    }
    let folder = home.join("Downloads");
    if folder.is_dir() { folder } else { home }
}

#[cfg(windows)]
fn known_downloads(home: &Path) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
            "/v",
            "{374DE290-123F-4565-9164-39C4925E467B}",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("REG_"))?;
    let value = line.split("REG_EXPAND_SZ").nth(1).or_else(|| line.split("REG_SZ").nth(1))?.trim();
    let expanded = value.replace("%USERPROFILE%", &home.display().to_string());
    (!expanded.is_empty()).then(|| PathBuf::from(expanded))
}

/// Отметка времени для поиска переименованных файлов: всё, что скачано с этой минуты (с запасом).
pub fn downloads_since() -> SystemTime {
    SystemTime::now() - std::time::Duration::from_secs(60)
}

/// Какие из файлов лежат в `folder`: путь в сборке → файл. По имени (с проверкой суммы, если она известна) или,
/// если браузер переименовал файл («mod (1).jar»), по размеру и сумме среди файлов, появившихся после `since`.
pub fn match_downloads(items: &[&PackFile], folder: &Path, since: SystemTime) -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    let Ok(dir) = fs::read_dir(folder) else { return out };
    let entries: Vec<(String, PathBuf, u64, SystemTime)> = dir
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            if PARTIAL.iter().any(|p| lower.ends_with(p)) {
                return None;
            }
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            Some((name, e.path(), meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect();
    let ok = |path: &Path, hashes: &HashMap<String, String>| hashes.is_empty() || crate::hash::verify(path, hashes).unwrap_or(false);
    for item in items {
        let wanted = item.path.rsplit('/').next().unwrap_or(&item.path);
        if let Some((_, path, _, _)) = entries.iter().find(|(n, ..)| n == wanted) {
            if ok(path, &item.hashes) {
                out.insert(item.path.clone(), path.clone());
                continue;
            }
        }
        if item.hashes.is_empty() || item.size == 0 {
            continue; // Без размера и суммы переименованный файл не узнать
        }
        if let Some((_, path, ..)) =
            entries.iter().find(|(_, path, size, modified)| *size == item.size && *modified >= since && ok(path, &item.hashes))
        {
            out.insert(item.path.clone(), path.clone());
        }
    }
    out
}

/// Кладёт скачанный файл в сборку (копией — в «Загрузках» он остаётся). Выключенный мод остаётся выключенным.
pub fn place(item: &PackFile, source: &Path, game_dir: &Path) -> Result<PathBuf> {
    let relative = on_disk(game_dir, &item.path).unwrap_or_else(|| item.path.clone());
    let Some(rel) = safe_relative(&relative) else { bail!(tr!("недопустимый путь {0}", relative)) };
    let dest = game_dir.join(rel);
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    let part = PathBuf::from(format!("{}.part", dest.display()));
    fs::copy(source, &part)?;
    fs::rename(&part, &dest)?;
    Ok(dest)
}

/// Файлы «только с сайта» из «Загрузок» — в сборку. Возвращает пути разложенных файлов (в сборке).
pub fn pick_downloads(items: &[&PackFile], game_dir: &Path, folder: &Path, since: SystemTime) -> Vec<String> {
    let found = match_downloads(items, folder, since);
    let mut picked = Vec::new();
    for item in items {
        if let Some(source) = found.get(&item.path) {
            if place(item, source, game_dir).is_ok() {
                picked.push(item.path.clone());
            }
        }
    }
    picked
}

// --- Замены в состоянии сборки ---

/// Путь файла сборки → путь замены с Modrinth.
pub fn substitutes_of(game_dir: &Path) -> HashMap<String, String> {
    load_state(game_dir)
        .and_then(|s| s["substitutes"].as_object().cloned())
        .map(|m| m.into_iter().filter_map(|(k, v)| v.as_str().map(|v| (k, v.to_string()))).collect())
        .unwrap_or_default()
}

/// Запоминает, что файл сборки `path` заменён файлом `relative` (похожим с Modrinth).
pub fn record_substitute(game_dir: &Path, path: &str, relative: &str) -> Result<()> {
    let Some(mut state) = load_state(game_dir) else { return Ok(()) };
    if !state["substitutes"].is_object() {
        state["substitutes"] = json!({});
    }
    state["substitutes"][path] = Value::from(relative);
    fs::write(state_path(game_dir), serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

/// Качает похожий файл с Modrinth рядом с тем местом, где должен лежать оригинал. Возвращает путь в сборке.
pub fn download_similar(agent: &ureq::Agent, item: &PackFile, sub: &Substitute, game_dir: &Path) -> Result<String> {
    let folder = item.path.rsplit_once('/').map(|(f, _)| f).unwrap_or("");
    let relative = if folder.is_empty() { sub.filename.clone() } else { format!("{folder}/{}", sub.filename) };
    let Some(rel) = safe_relative(&relative) else { bail!(tr!("недопустимое имя файла {0}", sub.filename)) };
    let dest = game_dir.join(rel);
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    let file = PackFile {
        path: relative.clone(),
        url: Some(sub.url.clone()),
        hashes: sub.hashes.clone(),
        size: sub.size,
        name: if sub.title.is_empty() { item.name.clone() } else { sub.title.clone() },
        ..Default::default()
    };
    let errors = modpack::download_to(agent, &[(&file, dest)], &|_, _, _| {}, &AtomicBool::new(false))?;
    if let Some((_, e)) = errors.into_iter().next() {
        bail!(e);
    }
    record_substitute(game_dir, &item.path, &relative)?;
    Ok(relative)
}

/// Файлы «только с сайта», которых всё ещё нет в сборке (ни оригинала, ни замены с Modrinth).
pub fn still_missing<'a>(items: &'a [PackFile], game_dir: &Path) -> Vec<&'a PackFile> {
    let subs = substitutes_of(game_dir);
    items
        .iter()
        .filter(|f| on_disk(game_dir, &f.path).is_none() && !subs.get(&f.path).is_some_and(|s| on_disk(game_dir, s).is_some()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, data: &[u8]) -> PackFile {
        use sha1::{Digest, Sha1};
        let sha = format!("{:x}", Sha1::digest(data));
        PackFile { path: path.into(), hashes: HashMap::from([("sha1".to_string(), sha)]), size: data.len() as u64, ..Default::default() }
    }

    #[test]
    fn picks_renamed_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let downloads = dir.path().join("dl");
        let game = dir.path().join("game");
        fs::create_dir_all(&downloads).unwrap();
        fs::write(downloads.join("a.jar"), b"AAA").unwrap();
        fs::write(downloads.join("b (1).jar"), b"BBB").unwrap();
        fs::write(downloads.join("c.jar"), b"wrong").unwrap();
        fs::write(downloads.join("d.jar.crdownload"), b"DDD").unwrap();
        let items = [item("mods/a.jar", b"AAA"), item("mods/b.jar", b"BBB"), item("mods/c.jar", b"CCC"), item("mods/d.jar", b"DDD")];
        let refs: Vec<&PackFile> = items.iter().collect();
        let since = SystemTime::now() - std::time::Duration::from_secs(60);
        let mut picked = pick_downloads(&refs, &game, &downloads, since);
        picked.sort();
        assert_eq!(picked, ["mods/a.jar", "mods/b.jar"]);
        assert_eq!(fs::read(game.join("mods/b.jar")).unwrap(), b"BBB");
        let left: Vec<&str> = still_missing(&items, &game).iter().map(|f| f.path.as_str()).collect();
        assert_eq!(left, ["mods/c.jar", "mods/d.jar"]);
    }
}
