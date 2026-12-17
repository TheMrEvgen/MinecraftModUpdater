//! Какая версия загрузчика нужна установленным модам (`loader_check.py`).
//!
//! Новые версии модов часто требуют более свежий загрузчик: обновил моды — игра не запускается, хотя виноват
//! не мод, а старый загрузчик. Требование читается из самого мода:
//! Fabric — `depends.fabricloader` в fabric.mod.json, Quilt — `quilt_loader.depends` в quilt.mod.json,
//! Forge / NeoForge — `[[dependencies.<мод>]]` с modId forge / neoforge и versionRange в mods.toml.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use regex::Regex;
use serde_json::Value;

use crate::model::ModEntry;

pub fn loader_id(loader: &str) -> Option<&'static str> {
    match loader {
        "fabric" => Some("fabricloader"),
        "quilt" => Some("quilt_loader"),
        "forge" => Some("forge"),
        "neoforge" => Some("neoforge"),
        _ => None,
    }
}

fn version_regex() -> Regex {
    Regex::new(r"\d+(?:\.\d+)*(?:[-+][\w.]+)?").unwrap()
}

/// Числовые части версии для сравнения: «0.16.10» > «0.16.9».
pub fn version_key(version: &str) -> Vec<u64> {
    Regex::new(r"\d+").unwrap().find_iter(version).take(4).filter_map(|m| m.as_str().parse().ok()).collect()
}

pub fn is_newer(a: &str, b: &str) -> bool {
    version_key(a) > version_key(b)
}

/// Наименьшая подходящая версия из условия Fabric («>=0.20.1», «^0.16.0», «0.15.x»); у списка — самая мягкая.
pub fn min_from_predicate(predicate: &Value) -> Option<String> {
    if let Some(list) = predicate.as_array() {
        let found: Vec<String> = list.iter().filter_map(min_from_predicate).collect();
        if found.len() != list.len() {
            return None; // Один из вариантов — «любая версия»
        }
        return found.into_iter().min_by_key(|v| version_key(v));
    }
    let text = predicate.as_str().unwrap_or_default().trim();
    if text.is_empty() || text == "*" {
        return None;
    }
    let re = version_regex();
    let mut lowest = None;
    for part in text.split_whitespace() {
        if part.starts_with('<') {
            continue; // «>=0.15.0 <0.17» — нужна нижняя граница
        }
        if let Some(m) = re.find(&part.replace(".x", "").replace(".*", "")) {
            lowest = Some(m.as_str().to_string());
        }
    }
    lowest
}

/// «[21.1.77,)» → 21.1.77; «[47,)» → 47; «*» или «» → None.
pub fn min_from_range(range: &str) -> Option<String> {
    let value = Regex::new(r"^\s*[\[(]\s*([^,\])]*)").unwrap().captures(range).map(|c| c[1].to_string()).unwrap_or_else(|| range.to_string());
    let value = value.trim();
    let re = version_regex();
    re.find(value).filter(|m| m.start() == 0 && m.end() == value.len()).map(|m| m.as_str().to_string())
}

fn read_entry(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut file = zip.by_name(name).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_requirement(path: &Path, loader: &str) -> Option<String> {
    let id = loader_id(loader)?;
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    match loader {
        "fabric" => {
            let data: Value = serde_json::from_str(&read_entry(&mut zip, "fabric.mod.json")?.replace(['\n', '\r', '\t'], " ")).ok()?;
            min_from_predicate(&data["depends"]["fabricloader"])
        }
        "quilt" => {
            let data: Value = serde_json::from_str(&read_entry(&mut zip, "quilt.mod.json")?).ok()?;
            let dep = data["quilt_loader"]["depends"].as_array()?.iter().find(|d| d["id"] == id)?.clone();
            min_from_predicate(&dep["versions"])
        }
        _ => {
            let text = read_entry(&mut zip, "META-INF/neoforge.mods.toml").or_else(|| read_entry(&mut zip, "META-INF/mods.toml"))?;
            let data: toml::Value = toml::from_str(&text).ok()?;
            for deps in data.get("dependencies")?.as_table()?.values() {
                for dep in deps.as_array().into_iter().flatten() {
                    let kind = dep.get("type").and_then(|t| t.as_str()).unwrap_or("required").to_lowercase();
                    let optional = kind != "required" || dep.get("mandatory").and_then(|m| m.as_bool()) == Some(false);
                    let mod_id = dep.get("modId").and_then(|m| m.as_str()).unwrap_or_default().to_lowercase();
                    if mod_id == id && !optional {
                        return min_from_range(dep.get("versionRange").and_then(|r| r.as_str()).unwrap_or_default());
                    }
                }
            }
            None
        }
    }
}

type CacheKey = (PathBuf, u64, u128, String);
static CACHE: Mutex<Option<HashMap<CacheKey, Option<String>>>> = Mutex::new(None);

/// Версия загрузчика, которую требует мод (None — не требует или не прочитать). Моды читаются один раз.
pub fn required_version(path: &Path, loader: &str) -> Option<String> {
    loader_id(loader)?;
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    let key = (path.to_path_buf(), meta.len(), mtime, loader.to_string());
    if let Some(found) = CACHE.lock().ok().and_then(|c| c.as_ref().and_then(|m| m.get(&key).cloned())) {
        return found;
    }
    let found = read_requirement(path, loader);
    if let Ok(mut cache) = CACHE.lock() {
        cache.get_or_insert_with(HashMap::new).insert(key, found.clone());
    }
    found
}

#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    /// Самая новая версия загрузчика, которую требуют моды
    pub version: String,
    /// Кто требует больше, чем стоит сейчас
    pub mods: Vec<String>,
}

/// Нужен ли модам загрузчик новее текущего.
pub fn check(entries: &[ModEntry], loader: &str, current: &str) -> Option<Requirement> {
    if current.is_empty() || loader_id(loader).is_none() {
        return None;
    }
    let mut needs: BTreeMap<String, String> = BTreeMap::new();
    for e in entries {
        if e.disabled || !e.has_file() || !e.file_name.to_lowercase().ends_with(".jar") {
            continue;
        }
        if let Some(version) = required_version(&e.path, loader).filter(|v| is_newer(v, current)) {
            needs.insert(if e.name.is_empty() { e.file_name.clone() } else { e.name.clone() }, version);
        }
    }
    let top = needs.values().max_by_key(|v| version_key(v))?.clone();
    Some(Requirement { version: top, mods: needs.into_keys().collect() })
}

/// «Модам нужен Fabric Loader 0.17.2 или новее, а у вас 0.16.9 (Sodium, Iris). С ним игра не запустится.»
pub fn need_text(need: &Requirement, loader: &str, current: &str) -> String {
    let title = match loader {
        "fabric" => "Fabric Loader",
        "quilt" => "Quilt Loader",
        "neoforge" => "NeoForge",
        "forge" => "Forge",
        other => other,
    };
    let mut names = need.mods.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
    if need.mods.len() > 4 {
        names += &tr!(" и ещё {0}", need.mods.len() - 4);
    }
    tr!("Модам нужен {0} {1} или новее, а у вас {2} ({3}). С ним игра не запустится.", title, need.version, current, names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    #[test]
    fn predicates_and_ranges() {
        assert_eq!(min_from_predicate(&json!(">=0.20.1")).as_deref(), Some("0.20.1"));
        assert_eq!(min_from_predicate(&json!("^0.16.0")).as_deref(), Some("0.16.0"));
        assert_eq!(min_from_predicate(&json!(">=0.15.0 <0.17")).as_deref(), Some("0.15.0"));
        assert_eq!(min_from_predicate(&json!("0.15.x")).as_deref(), Some("0.15"));
        assert_eq!(min_from_predicate(&json!(["^0.16", ">=0.15.11"])).as_deref(), Some("0.15.11"));
        assert_eq!(min_from_predicate(&json!(["*", ">=0.15"])), None);
        assert_eq!(min_from_predicate(&json!("*")), None);
        assert_eq!(min_from_range("[21.1.77,)").as_deref(), Some("21.1.77"));
        assert_eq!(min_from_range("[47,)").as_deref(), Some("47"));
        assert_eq!(min_from_range("*"), None);
        assert!(is_newer("0.16.10", "0.16.9"));
    }

    fn jar(dir: &Path, name: &str, files: &[(&str, &str)]) -> ModEntry {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (file, text) in files {
            zip.start_file(*file, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        ModEntry { path, file_name: name.into(), name: name.trim_end_matches(".jar").into(), ..ModEntry::default() }
    }

    #[test]
    fn mods_needing_newer_loader() {
        let dir = tempfile::tempdir().unwrap();
        let entries = vec![
            jar(dir.path(), "sodium.jar", &[("fabric.mod.json", r#"{"id": "sodium", "depends": {"fabricloader": ">=0.17.2"}}"#)]),
            jar(dir.path(), "old.jar", &[("fabric.mod.json", r#"{"id": "old", "depends": {"fabricloader": ">=0.14"}}"#)]),
            jar(dir.path(), "neo.jar", &[(
                "META-INF/neoforge.mods.toml",
                "modLoader=\"javafml\"\n[[dependencies.neo]]\nmodId=\"neoforge\"\ntype=\"required\"\nversionRange=\"[21.1.77,)\"\n",
            )]),
        ];
        let need = check(&entries, "fabric", "0.16.9").unwrap();
        assert_eq!((need.version.as_str(), need.mods.clone()), ("0.17.2", vec!["sodium".to_string()]));
        assert_eq!(check(&entries, "fabric", "0.17.2"), None);
        assert_eq!(check(&entries, "neoforge", "21.1.50").unwrap().version, "21.1.77");
    }
}
