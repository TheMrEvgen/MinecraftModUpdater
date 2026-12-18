//! Лишние библиотеки (как `unused_mods` Python-версии): библиотеки, которые не нужны ни одному установленному моду.
//!
//! В каждом моде записано, от чего он зависит:
//! * Fabric / Quilt — `depends` (и `recommends`) в fabric.mod.json / quilt.mod.json, свой id и `provides`;
//!   Fabric API отдаёт id всех своих модулей из вложенных jar (META-INF/jars);
//! * Forge / NeoForge — `[[dependencies.<мод>]]` в META-INF/mods.toml / neoforge.mods.toml и `modId`.
//!
//! Плюс зависимости версий из каталога. Библиотека — мод с единственной категорией «library» или из списка
//! известных. Если её id не упоминает ни один другой включённый мод — она, скорее всего, лишняя. Программа
//! только подсказывает: библиотеку могут использовать ресурспаки, шейдеры или сам человек.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use crate::jar::parse_lenient_json;
use crate::model::ModEntry;

/// Не моды: загрузчики, игра и Java — от них зависят все
const IGNORED_DEPENDENCIES: [&str; 8] = ["minecraft", "java", "fabricloader", "fabric-loader", "quilt_loader", "forge", "neoforge", "mixinextras"];
/// Известные библиотеки (id мода) — на случай, если у мода нет категории «library» в каталоге
const KNOWN_LIBRARIES: &[&str] = &[
    "fabric-api", "fabric", "qsl", "quilted_fabric_api", "cloth-config", "cloth_config", "cloth-config2",
    "architectury", "yet_another_config_lib_v3", "yacl", "geckolib", "geckolib3", "owo", "owo-lib",
    "fabric-language-kotlin", "kotlinforforge", "forgeconfigapiport", "balm", "puzzleslib", "collective",
    "cristellib", "resourcefullib", "resourcefulconfig", "bookshelf", "moonlight", "playeranimator",
    "player-animator", "curios", "trinkets", "cardinal-components", "cardinal-components-base", "libipn",
    "midnightlib", "lithostitched", "terrablender", "citadel", "sophisticatedcore", "kotlinlibraries",
    "fzzy_config", "konkrete", "melody", "iceberg", "framework", "glitchcore", "bclib",
    "creativecore", "supermartijn642corelib", "supermartijn642configlib", "placebo", "zeta", "jamlib",
    "satin", "lambdynamiclights_api", "cicada", "athena", "blueprint", "coroutil", "azurelib", "smartbrainlib",
];
const LOADER_CATEGORIES: [&str; 7] = ["fabric", "quilt", "forge", "neoforge", "liteloader", "modloader", "rift"];

/// Fabric API раньше назывался «fabric» — моды до сих пор зависят от обоих id
fn alias(id: &str) -> Option<&'static str> {
    match id {
        "fabric" => Some("fabric-api"),
        "fabric-api" => Some("fabric"),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct JarInfo {
    /// Какие id мод даёт (свой, provides, вложенные модули)
    pub ids: HashSet<String>,
    /// Собственные id (без вложенных jar) — по ним видно, что это за мод
    pub own: HashSet<String>,
    /// От каких id зависит (обязательно или по желанию)
    pub depends: HashSet<String>,
    /// Метаданные прочитаны
    pub readable: bool,
}

type Stamp = (PathBuf, u64, Option<std::time::SystemTime>);
static CACHE: Mutex<Option<HashMap<Stamp, JarInfo>>> = Mutex::new(None);

/// Список id в метаданных бывает строками или объектами `{"id": …}`.
fn ids_of(value: Option<&Value>) -> HashSet<String> {
    let Some(Value::Array(items)) = value else { return HashSet::new() };
    items
        .iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => o.get("id").and_then(Value::as_str).map(str::to_string),
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .collect()
}

fn keys_of(value: Option<&Value>) -> impl Iterator<Item = String> + '_ {
    value.and_then(Value::as_object).into_iter().flat_map(|o| o.keys().map(|k| k.to_lowercase()))
}

fn read_member<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    let mut file = zip.by_name(name).ok()?;
    let mut data = Vec::with_capacity(file.size() as usize);
    file.read_to_end(&mut data).ok()?;
    Some(data)
}

fn read_zip<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, info: &mut JarInfo, nested: &mut HashSet<String>, depth: usize) {
    if let Some(data) = read_member(zip, "fabric.mod.json").and_then(|b| parse_lenient_json(&b)) {
        info.ids.extend(data.get("id").and_then(Value::as_str).map(str::to_lowercase));
        info.ids.extend(ids_of(data.get("provides")));
        for key in ["depends", "recommends"] {
            info.depends.extend(keys_of(data.get(key)));
        }
        info.readable = true;
        if depth == 0 {
            // Вложенные модули (Fabric API): их id тоже «даёт» этот jar
            let files: Vec<String> = data
                .get("jars")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|j| j.get("file").and_then(Value::as_str).map(str::to_string))
                .collect();
            for path in files {
                let Some(bytes) = read_member(zip, &path) else { continue };
                if let Ok(mut inner) = zip::ZipArchive::new(Cursor::new(bytes)) {
                    let mut sub = JarInfo::default();
                    read_zip(&mut inner, &mut sub, &mut HashSet::new(), depth + 1);
                    nested.extend(sub.ids);
                }
            }
        }
    }
    if let Some(data) = read_member(zip, "quilt.mod.json").and_then(|b| parse_lenient_json(&b)) {
        let loader = data.get("quilt_loader");
        info.ids.extend(loader.and_then(|l| l.get("id")).and_then(Value::as_str).map(str::to_lowercase));
        info.ids.extend(ids_of(loader.and_then(|l| l.get("provides"))));
        info.depends.extend(ids_of(loader.and_then(|l| l.get("depends"))));
        info.readable = true;
    }
    for toml_path in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        let Some(bytes) = read_member(zip, toml_path) else { continue };
        let Ok(doc) = String::from_utf8_lossy(&bytes).parse::<toml::Table>() else { continue };
        for m in doc.get("mods").and_then(|m| m.as_array()).into_iter().flatten() {
            info.ids.extend(m.get("modId").and_then(|v| v.as_str()).map(str::to_lowercase));
        }
        for deps in doc.get("dependencies").and_then(|d| d.as_table()).into_iter().flat_map(|t| t.values()) {
            for dep in deps.as_array().into_iter().flatten() {
                info.depends.extend(dep.get("modId").and_then(|v| v.as_str()).map(str::to_lowercase));
            }
        }
        info.readable = true;
    }
}

/// id и зависимости мода из его метаданных (кэш — по пути, размеру и времени изменения).
pub fn read_jar(path: &Path) -> JarInfo {
    let Ok(meta) = std::fs::metadata(path) else { return JarInfo::default() };
    let key: Stamp = (path.to_path_buf(), meta.len(), meta.modified().ok());
    if let Some(found) = CACHE.lock().ok().and_then(|c| c.as_ref().and_then(|m| m.get(&key).cloned())) {
        return found;
    }
    let mut info = JarInfo::default();
    let mut nested = HashSet::new();
    if let Ok(mut zip) = File::open(path).map(std::io::BufReader::new).map(zip::ZipArchive::new) {
        if let Ok(zip) = zip.as_mut() {
            read_zip(zip, &mut info, &mut nested, 0);
        }
    }
    info.own = info.ids.clone();
    info.ids.extend(nested);
    info.depends.retain(|d| !IGNORED_DEPENDENCIES.contains(&d.as_str()));
    let ids = info.ids.clone();
    info.depends.retain(|d| !ids.contains(d)); // Модули одного jar зависят друг от друга — это не «чужая» зависимость
    if let Ok(mut cache) = CACHE.lock() {
        cache.get_or_insert_with(HashMap::new).insert(key, info.clone());
    }
    info
}

/// Библиотека: известная по id или с единственной категорией «library» в каталоге. Моды, которые отмечают себя
/// библиотекой вместе с другими категориями (More Culling: library + optimization), — сами по себе полезны.
/// Сверяются собственные id: мод с библиотекой внутри (Simple HUD с Cloth Config) — не библиотека.
pub fn is_library(entry: &ModEntry, info: &JarInfo) -> bool {
    let categories: HashSet<&str> =
        entry.categories.iter().map(String::as_str).filter(|c| !LOADER_CATEGORIES.contains(c)).collect();
    (categories.len() == 1 && categories.contains("library")) || info.own.iter().any(|id| KNOWN_LIBRARIES.contains(&id.as_str()))
}

fn usable(e: &ModEntry) -> bool {
    !e.disabled && e.file_name.to_lowercase().ends_with(".jar") && e.path.is_file()
}

/// Включённые библиотеки, которые не нужны ни одному другому включённому моду — ни по метаданным jar, ни по
/// зависимостям из каталога. Возвращает пути файлов. Библиотеки с нечитаемыми метаданными не трогаем.
pub fn find_unused(entries: &[ModEntry]) -> HashSet<PathBuf> {
    let mut seen = HashSet::new();
    let unique: Vec<&ModEntry> = entries.iter().filter(|e| usable(e) && seen.insert(e.path.clone())).collect();
    let infos: Vec<JarInfo> = unique.iter().map(|e| read_jar(&e.path)).collect();
    let mut result = HashSet::new();
    for (i, lib) in unique.iter().enumerate() {
        let info = &infos[i];
        if !info.readable || info.ids.is_empty() || !is_library(lib, info) {
            continue;
        }
        let mut wanted = info.ids.clone();
        wanted.extend(info.ids.iter().filter_map(|id| alias(id)).map(str::to_string));
        let used = unique.iter().enumerate().any(|(j, other)| {
            if i == j {
                return false;
            }
            let by_jar = !infos[j].depends.is_disjoint(&wanted);
            let by_catalog = lib.project_id.as_ref().is_some_and(|id| {
                other.deps.iter().any(|(dep, kind)| dep == id && (kind == "required" || kind == "optional"))
            });
            by_jar || by_catalog
        });
        if !used {
            result.insert(lib.path.clone());
        }
    }
    result
}

/// Ставит пометку лишним библиотекам и снимает с остальных. Возвращает число помеченных файлов.
pub fn mark(entries: &mut [ModEntry]) -> usize {
    let found = find_unused(entries);
    let reason = crate::tr!("похоже, лишняя библиотека: ни один мод в сборке её не использует");
    for entry in entries.iter_mut() {
        entry.unused = (!entry.disabled && found.contains(&entry.path)).then(|| reason.to_string());
    }
    found.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn jar(dir: &Path, name: &str, entries: &[(&str, Vec<u8>)]) -> PathBuf {
        let path = dir.join(name);
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        for (entry, data) in entries {
            writer.start_file(*entry, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    fn entry(path: PathBuf, categories: &[&str]) -> ModEntry {
        ModEntry {
            file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            categories: categories.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn unused_library_found_and_nested_modules_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut module = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut module));
            w.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(br#"{"id": "fabric-rendering-v1"}"#).unwrap();
            w.finish().unwrap();
        }
        let api = jar(dir.path(), "fabric-api.jar", &[
            ("fabric.mod.json", br#"{"id": "fabric-api", "jars": [{"file": "META-INF/jars/r.jar"}]}"#.to_vec()),
            ("META-INF/jars/r.jar", module),
        ]);
        let cloth = jar(dir.path(), "cloth.jar", &[("fabric.mod.json", br#"{"id": "cloth-config", "depends": {"fabricloader": "*"}}"#.to_vec())]);
        let geo = jar(dir.path(), "geckolib.jar", &[("META-INF/mods.toml", b"[[mods]]\nmodId=\"geckolib\"\n".to_vec())]);
        let user = jar(dir.path(), "sodium.jar", &[("fabric.mod.json", b"{\"id\": \"sodium\", \"depends\": {\"fabric-rendering-v1\": \"*\",\n \"minecraft\": \"1.21\"}}".to_vec())]);
        let more = jar(dir.path(), "moreculling.jar", &[("fabric.mod.json", br#"{"id": "moreculling"}"#.to_vec())]);

        let mut entries = vec![
            entry(api.clone(), &[]),
            entry(cloth.clone(), &["library"]),
            entry(geo.clone(), &[]),
            entry(user, &["optimization"]),
            entry(more, &["library", "optimization"]),
        ];
        // GeckoLib нужен моду по каталогу
        entries[2].project_id = Some("geo".into());
        entries[3].deps = vec![("geo".into(), "required".into())];
        assert_eq!(read_jar(&api).ids, HashSet::from(["fabric-api".to_string(), "fabric-rendering-v1".to_string()]));
        assert_eq!(find_unused(&entries), HashSet::from([cloth.clone()]));
        assert_eq!(mark(&mut entries), 1);
        assert!(entries[1].unused.is_some() && entries[0].unused.is_none());
        // Выключенный мод не держит библиотеку и сам не помечается
        entries[1].disabled = true;
        assert_eq!(mark(&mut entries), 0);
        assert!(entries[1].unused.is_none());
    }
}
