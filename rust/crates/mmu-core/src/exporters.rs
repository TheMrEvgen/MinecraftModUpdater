//! Обмен сборками (перенос `exporters.py`): строка «Поделиться», JSON для сервера, .mrpack и архив
//! CurseForge (.zip с manifest.json). Форматы те же, что у Python-версии: строку из одной версии
//! можно открыть в другой.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use zip::write::SimpleFileOptions;

use crate::curseforge;
use crate::model::ModEntry;

pub const SHARE_FORMAT_VERSION: u64 = 2;
/// Откуда .mrpack разрешает скачивать файлы (спецификация Modrinth); CurseForge сюда не входит
pub const MRPACK_HOSTS: &[&str] = &["cdn.modrinth.com", "github.com", "raw.githubusercontent.com", "gitlab.com"];
pub const CURSEFORGE_OVERRIDES: &str = "overrides";
/// Настройки сборки, которые кладутся в архив CurseForge
pub const CURSEFORGE_EXPORT_FOLDERS: &[&str] = &["config", "defaultconfigs", "kubejs"];

/// Установленные моды с проектом в каталоге, без повторов по проекту.
pub fn installed_entries(entries: &[ModEntry]) -> Vec<&ModEntry> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|e| e.has_file())
        .filter(|e| e.project_id.as_ref().is_some_and(|p| seen.insert(p.clone())))
        .collect()
}

// --- Строка «Поделиться» и JSON для сервера ---

pub fn share_data(entries: &[ModEntry], game_version: &str, loader: &str, strict: bool) -> Value {
    let mods: serde_json::Map<String, Value> = installed_entries(entries)
        .into_iter()
        .map(|e| (e.project_id.clone().unwrap_or_default(), Value::from(e.current_version())))
        .collect();
    json!({"v": SHARE_FORMAT_VERSION, "mc": game_version, "l": loader, "strict": strict, "mods": mods})
}

pub fn encode_share(data: &Value) -> String {
    let text = serde_json::to_string(data).unwrap_or_default();
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    let _ = encoder.write_all(text.as_bytes());
    let compressed = encoder.finish().unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE.encode(compressed)
}

pub fn decode_share(text: &str) -> Result<Value> {
    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let raw = base64::engine::general_purpose::URL_SAFE
        .decode(cleaned.as_bytes())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(cleaned.trim_end_matches('=').as_bytes()))
        .context(tr!("Некорректная строка: это не строка сборки"))?;
    let mut json = String::new();
    flate2::read::ZlibDecoder::new(raw.as_slice()).read_to_string(&mut json).context(tr!("Некорректная строка: не распаковывается"))?;
    serde_json::from_str(&json).context(tr!("Некорректная строка: внутри не JSON"))
}

/// Разобранная строка сборки (форматы v1 и v2).
#[derive(Debug, Clone, PartialEq)]
pub struct ImportRequest {
    pub version: u64,
    pub game_version: String,
    pub loader: String,
    /// Проект → версия (в v1 версий нет — пустые строки)
    pub mods: Vec<(String, String)>,
    pub strict: bool,
}

pub fn parse_share(data: &Value) -> Result<ImportRequest> {
    let Some(obj) = data.as_object().filter(|o| ["v", "mc", "l"].iter().all(|k| o.contains_key(*k))) else {
        bail!(tr!("Неверный формат данных."));
    };
    let text = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    let version = obj["v"].as_u64().unwrap_or(0);
    let (mods, strict) = match version {
        1 => {
            let list = obj.get("p").cloned().unwrap_or(json!([]));
            let Some(list) = list.as_array() else { bail!(tr!("Неверный формат списка модов.")) };
            (list.iter().filter_map(Value::as_str).map(|p| (p.to_string(), String::new())).collect(), false)
        }
        2 => {
            let map = obj.get("mods").cloned().unwrap_or(json!({}));
            let Some(map) = map.as_object() else { bail!(tr!("Неверный формат списка модов.")) };
            (map.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect(), obj["strict"] == true)
        }
        _ => bail!(tr!("Неподдерживаемая версия формата данных.")),
    };
    Ok(ImportRequest { version, game_version: text(&obj["mc"]), loader: text(&obj["l"]), mods, strict })
}

pub fn save_server_json(path: &Path, data: &Value) -> Result<()> {
    fs::write(path, serde_json::to_string_pretty(data)?)?;
    Ok(())
}

// --- .mrpack ---

fn env_value(value: &str) -> &str {
    if matches!(value, "required" | "optional" | "unsupported") { value } else { "required" }
}

pub fn mrpack_loader_key(loader: &str) -> String {
    if matches!(loader, "fabric" | "quilt") { format!("{loader}-loader") } else { loader.to_string() }
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    rest.split(['/', '?', '#']).next().unwrap_or("").rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("")
}

pub fn mrpack_allowed(url: &str) -> bool {
    !url.is_empty() && MRPACK_HOSTS.contains(&host(url))
}

/// Индекс .mrpack. Второе значение — названия модов, которые формат не позволяет сослать (например, с CurseForge).
pub fn mrpack_index(entries: &[ModEntry], game_version: &str, loader: &str, loader_version: &str, name: &str) -> (Value, Vec<String>) {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    for entry in installed_entries(entries) {
        let Some(file) = entry.installed.as_ref().and_then(|v| v.primary_file()) else { continue };
        if !mrpack_allowed(&file.url) {
            skipped.push(if entry.name.is_empty() { file.filename.clone() } else { entry.name.clone() });
            continue;
        }
        files.push(json!({
            "path": format!("mods/{}", file.filename),
            "hashes": {"sha1": file.hashes.get("sha1").cloned().unwrap_or_default(),
                       "sha512": file.hashes.get("sha512").cloned().unwrap_or_default()},
            "env": {"client": env_value(&entry.client_side), "server": env_value(&entry.server_side)},
            "downloads": [file.url],
            "fileSize": file.size,
        }));
    }
    let name = if name.is_empty() { format!("Modpack {game_version}") } else { name.to_string() };
    let mut deps = serde_json::Map::new();
    deps.insert("minecraft".into(), game_version.into());
    deps.insert(mrpack_loader_key(loader), loader_version.into());
    let index = json!({
        "formatVersion": 1, "game": "minecraft", "versionId": name, "name": name,
        "dependencies": deps, "files": files,
    });
    (index, skipped)
}

fn deflated() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true)
}

/// Временный файл рядом с `path` («имя.zip.part»): архив подменяет итоговый только целиком.
fn part_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    path.with_file_name(name)
}

pub fn write_mrpack(path: &Path, index: &Value) -> Result<()> {
    let part = part_path(path);
    let mut zip = zip::ZipWriter::new(File::create(&part)?);
    zip.start_file("modrinth.index.json", deflated())?;
    zip.write_all(serde_json::to_string_pretty(index)?.as_bytes())?;
    zip.finish()?;
    fs::rename(&part, path)?;
    Ok(())
}

// --- Сборка CurseForge ---

/// «forge-47.2.0», «neoforge-21.1.77», «fabric-0.16.5» — как загрузчик записан в manifest.json.
pub fn curseforge_loader_id(loader: &str, game_version: &str, loader_version: &str) -> String {
    let version = if loader == "forge" { crate::modpack::forge_version(game_version, loader_version) } else { loader_version.to_string() };
    format!("{loader}-{version}")
}

/// `files` — (id проекта, id файла) модов с CurseForge.
pub fn curseforge_manifest(name: &str, version: &str, game_version: &str, loader: &str, loader_version: &str, files: &[(u64, u64)]) -> Value {
    let loaders = if loader.is_empty() {
        json!([])
    } else {
        json!([{"id": curseforge_loader_id(loader, game_version, loader_version), "primary": true}])
    };
    json!({
        "minecraft": {"version": game_version, "modLoaders": loaders},
        "manifestType": "minecraftModpack", "manifestVersion": 1,
        "name": name, "version": if version.is_empty() { "1.0" } else { version }, "author": "",
        "files": files.iter().map(|(p, f)| json!({"projectID": p, "fileID": f, "required": true})).collect::<Vec<_>>(),
        "overrides": CURSEFORGE_OVERRIDES,
    })
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Пишет .zip сборки CurseForge. `overrides` — (файл или папка на диске, путь в папке игры); папки — целиком.
/// Возвращает число файлов в overrides.
pub fn write_curseforge_pack(path: &Path, manifest: &Value, overrides: &[(PathBuf, String)], progress: &dyn Fn(usize, usize)) -> Result<usize> {
    let mut items: Vec<(PathBuf, String)> = Vec::new();
    for (source, relative) in overrides {
        if source.is_dir() {
            let mut files = Vec::new();
            walk(source, &mut files);
            for file in files {
                let inner = file.strip_prefix(source).unwrap_or(&file).to_string_lossy().replace('\\', "/");
                items.push((file, format!("{}/{inner}", relative.trim_end_matches('/'))));
            }
        } else if source.is_file() {
            items.push((source.clone(), relative.clone()));
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = part_path(path);
    let result = (|| -> Result<()> {
        let mut zip = zip::ZipWriter::new(File::create(&part)?);
        zip.start_file("manifest.json", deflated())?;
        zip.write_all(serde_json::to_string_pretty(manifest)?.as_bytes())?;
        for (i, (source, relative)) in items.iter().enumerate() {
            zip.start_file(format!("{CURSEFORGE_OVERRIDES}/{relative}"), deflated())?;
            std::io::copy(&mut File::open(source).with_context(|| tr!("не читается {0}", source.display()))?, &mut zip)?;
            progress(i + 1, items.len());
        }
        zip.finish()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result?;
    fs::rename(&part, path)?;
    Ok(items.len())
}

/// Экспорт сборки в формат CurseForge. Моды, опознанные на CurseForge (уже как моды CurseForge или по
/// отпечатку файла), записываются ссылкой; остальные кладутся в архив целиком. Возвращает (по ссылке, в архиве).
#[allow(clippy::too_many_arguments)]
pub fn curseforge_export(
    cf: &curseforge::Client,
    path: &Path,
    entries: &[ModEntry],
    game_dir: &Path,
    name: &str,
    game_version: &str,
    loader: &str,
    loader_version: &str,
) -> Result<(usize, usize)> {
    let mut refs: BTreeMap<u64, u64> = BTreeMap::new();
    let mut unknown: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries.iter().filter(|e| e.has_file() && !e.disabled && e.path.is_file()) {
        if !seen.insert(entry.path.to_string_lossy().to_lowercase()) {
            continue;
        }
        let file_id = entry.installed.as_ref().and_then(|v| v.id.strip_prefix("cf-file:")).and_then(|id| id.parse::<u64>().ok());
        match (entry.project_id.as_deref().and_then(curseforge::mod_id), file_id) {
            (Some(project), Some(file)) => {
                refs.insert(project, file);
            }
            _ => unknown.push(entry.path.clone()),
        }
    }
    if !unknown.is_empty() && cf.available() {
        // Мод с Modrinth часто есть и на CurseForge — ищем по отпечатку
        let prints: BTreeMap<u32, PathBuf> =
            unknown.iter().filter_map(|p| curseforge::file_fingerprint(p).ok().map(|fp| (fp, p.clone()))).collect();
        let keys: Vec<u32> = prints.keys().copied().collect();
        if let Ok(matches) = cf.match_fingerprints(&keys) {
            for (fp, (file, mod_id)) in matches {
                let file_id = file["id"].as_u64().unwrap_or(0);
                if let (true, Some(path)) = (mod_id != 0 && file_id != 0, prints.get(&fp)) {
                    refs.insert(mod_id, file_id);
                    unknown.retain(|p| p != path);
                }
            }
        }
    }
    let mut overrides: Vec<(PathBuf, String)> = unknown
        .iter()
        .map(|p| (p.clone(), format!("mods/{}", crate::jar::enabled_name(&p.file_name().unwrap_or_default().to_string_lossy()))))
        .collect();
    for folder in CURSEFORGE_EXPORT_FOLDERS {
        if game_dir.join(folder).is_dir() {
            overrides.push((game_dir.join(folder), folder.to_string()));
        }
    }
    let files: Vec<(u64, u64)> = refs.into_iter().collect();
    let manifest = curseforge_manifest(name, "1.0", game_version, loader, loader_version, &files);
    write_curseforge_pack(path, &manifest, &overrides, &|_, _| {})?;
    Ok((files.len(), unknown.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modrinth::{Version, VersionFile};

    fn entry(pid: &str, version: &str, url: &str) -> ModEntry {
        ModEntry {
            path: PathBuf::from(format!("C:/mods/{pid}.jar")),
            file_name: format!("{pid}.jar"),
            name: pid.to_uppercase(),
            project_id: Some(pid.into()),
            installed: Some(Version {
                version_number: version.into(),
                files: vec![VersionFile { url: url.into(), filename: format!("{pid}.jar"), size: 10, ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn share_roundtrip() {
        let entries = vec![entry("AANobbMI", "0.6.6", ""), entry("AANobbMI", "0.6.6", ""), entry("P7dR8mSH", "0.110", "")];
        let data = share_data(&entries, "1.21.1", "fabric", true);
        let text = encode_share(&data);
        let request = parse_share(&decode_share(&text).unwrap()).unwrap();
        assert_eq!(request.mods.len(), 2);
        assert!(request.strict);
        assert_eq!(request.game_version, "1.21.1");
        assert!(decode_share("not a share string").is_err());
    }

    #[test]
    fn python_share_string_decodes() {
        // Строка, которую выдаёт Python-версия (exporters.encode_share_string)
        let python = "eNqrVipTsjLSUcpNVrJSMtQzMtQzVNJRygFy0hKTijKTgZziEiBdomSVlphTnApUmZ9SrGRVreTo6JeflOTrCVSamwzRqWugZ6ZnBtQSYJ4SZJEb7AGUM9AzNDTQM9CGml1bCwDqLB3Y";
        let request = parse_share(&decode_share(python).unwrap()).unwrap();
        assert_eq!(request.mods[0], ("AANobbMI".to_string(), "mc1.21.1-0.6.6".to_string()));
        assert_eq!(request.loader, "fabric");
        assert!(!request.strict);
        let v1 = encode_share(&json!({"v": 1, "mc": "1.20.1", "l": "forge", "p": ["abc"]}));
        assert_eq!(parse_share(&decode_share(&v1).unwrap()).unwrap().mods, vec![("abc".to_string(), String::new())]);
    }

    #[test]
    fn mrpack_skips_curseforge() {
        let entries = vec![entry("a", "1", "https://cdn.modrinth.com/data/a.jar"), entry("cf:1", "2", "https://edge.forgecdn.net/x.jar")];
        let (index, skipped) = mrpack_index(&entries, "1.21.1", "fabric", "0.16.9", "Pack");
        assert_eq!(index["files"].as_array().unwrap().len(), 1);
        assert_eq!(index["dependencies"]["fabric-loader"], "0.16.9");
        assert_eq!(skipped, vec!["CF:1".to_string()]);
        assert!(!mrpack_allowed("https://evil.com/cdn.modrinth.com/x"));
    }

    #[test]
    fn curseforge_pack_with_overrides() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("config/sub")).unwrap();
        fs::write(dir.path().join("config/sub/a.toml"), "x=1").unwrap();
        fs::write(dir.path().join("options.txt"), "fov:1").unwrap();
        let manifest = curseforge_manifest("P", "", "1.20.1", "forge", "1.20.1-47.2.0", &[(1, 2)]);
        assert_eq!(manifest["minecraft"]["modLoaders"][0]["id"], "forge-47.2.0");
        let out = dir.path().join("out/P.zip");
        let count = write_curseforge_pack(
            &out,
            &manifest,
            &[(dir.path().join("config"), "config".into()), (dir.path().join("options.txt"), "options.txt".into())],
            &|_, _| {},
        )
        .unwrap();
        assert_eq!(count, 2);
        let mut zip = zip::ZipArchive::new(File::open(&out).unwrap()).unwrap();
        assert!(zip.by_name("overrides/config/sub/a.toml").is_ok());
        assert!(zip.by_name("manifest.json").is_ok());
    }
}
