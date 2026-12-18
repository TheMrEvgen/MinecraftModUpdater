//! Чтение сведений о моде из самого jar-файла: fabric.mod.json, quilt.mod.json,
//! (neoforge.)mods.toml и MANIFEST.MF.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::Value;

pub const DISABLED_SUFFIX: &str = ".disabled";

/// Сведения из jar. Пустая версия — в файле её нет.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JarMeta {
    pub name: String,
    pub version: String,
    /// id проекта Modrinth, если автор указал его в fabric.mod.json (`custom.modrinth`)
    pub modrinth_id: Option<String>,
    /// id модов внутри jar (fabric.mod.json, quilt.mod.json, mods.toml), в нижнем регистре
    pub ids: Vec<String>,
    pub description: String,
    /// Ссылки на исходники, сайт и баг-трекер — по ним мод связывается с GitHub
    pub urls: Vec<String>,
}

pub fn is_disabled(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().ends_with(DISABLED_SUFFIX)
}

/// Имя файла без суффикса `.disabled`.
pub fn enabled_name(file_name: &str) -> &str {
    if is_disabled(file_name) {
        &file_name[..file_name.len() - DISABLED_SUFFIX.len()]
    } else {
        file_name
    }
}

/// Файл мода: `*.jar` или выключенный `*.jar.disabled`.
pub fn is_mod_file(file_name: &str) -> bool {
    enabled_name(file_name).to_ascii_lowercase().ends_with(".jar")
}

fn stem(file_name: &str) -> String {
    let name = enabled_name(file_name);
    name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string()
}

/// JSON из модов часто содержит «сырые» переводы строк внутри строк (Python читает их с strict=False).
pub(crate) fn parse_lenient_json(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}');
    let cleaned: String = text.chars().map(|c| if c < ' ' { ' ' } else { c }).collect();
    serde_json::from_str(&cleaned).ok()
}

fn read_entry(zip: &mut zip::ZipArchive<File>, name: &str) -> Option<Vec<u8>> {
    let mut file = zip.by_name(name).ok()?;
    let mut buf = Vec::with_capacity(file.size() as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn value_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn contact_urls(contact: Option<&Value>) -> Vec<String> {
    let Some(contact) = contact.filter(|c| c.is_object()) else { return Vec::new() };
    ["sources", "homepage", "issues"]
        .iter()
        .filter_map(|k| contact.get(*k).and_then(Value::as_str))
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .collect()
}

const JAR_VERSION_PLACEHOLDER: &str = "${file.jarVersion}";

/// Читает сведения о моде. Если файл не читается, имя берётся из имени файла.
pub fn read_meta(path: &Path) -> JarMeta {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut meta = JarMeta { name: stem(&file_name), ..Default::default() };
    let Ok(file) = File::open(path) else { return meta };
    let Ok(mut zip) = zip::ZipArchive::new(file) else { return meta };

    if let Some(json) = read_entry(&mut zip, "fabric.mod.json").and_then(|b| parse_lenient_json(&b)) {
        if let Some(name) = value_str(json.get("name")) {
            meta.name = name;
        }
        meta.version = value_str(json.get("version")).unwrap_or_default();
        meta.modrinth_id = json.pointer("/custom/modrinth").and_then(Value::as_str).map(str::to_string);
        meta.ids = value_str(json.get("id")).map(|i| i.to_lowercase()).into_iter().collect();
        meta.description = value_str(json.get("description")).unwrap_or_default();
        meta.urls = contact_urls(json.get("contact"));
        return meta;
    }
    if let Some(json) = read_entry(&mut zip, "quilt.mod.json").and_then(|b| parse_lenient_json(&b)) {
        if let Some(name) = value_str(json.pointer("/quilt_loader/metadata/name")) {
            meta.name = name;
        }
        meta.version = value_str(json.pointer("/quilt_loader/version")).unwrap_or_default();
        meta.ids = value_str(json.pointer("/quilt_loader/id")).map(|i| i.to_lowercase()).into_iter().collect();
        meta.description = value_str(json.pointer("/quilt_loader/metadata/description")).unwrap_or_default();
        meta.urls = contact_urls(json.pointer("/quilt_loader/metadata/contact"));
        return meta;
    }

    let toml_bytes = read_entry(&mut zip, "META-INF/neoforge.mods.toml")
        .or_else(|| read_entry(&mut zip, "META-INF/mods.toml"));
    let mut toml_version = None;
    if let Some(bytes) = toml_bytes {
        if let Ok(doc) = String::from_utf8_lossy(&bytes).parse::<toml::Table>() {
            let mods = doc.get("mods").and_then(|m| m.as_array()).cloned().unwrap_or_default();
            meta.ids = mods.iter().filter_map(|m| m.get("modId").and_then(|v| v.as_str())).map(str::to_lowercase).collect();
            if let Some(first) = mods.first() {
                if let Some(name) = first.get("displayName").and_then(|v| v.as_str()) {
                    meta.name = name.to_string();
                }
                toml_version = first.get("version").and_then(|v| v.as_str()).map(str::to_string);
                meta.description = first.get("description").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                meta.urls.extend(first.get("displayURL").and_then(|v| v.as_str()).map(str::to_string));
            }
            meta.urls.extend(doc.get("issueTrackerURL").and_then(|v| v.as_str()).map(str::to_string));
        }
    }
    match toml_version {
        Some(v) if !v.is_empty() && v != JAR_VERSION_PLACEHOLDER => meta.version = v,
        _ => {
            // Версия в TOML — заглушка или её нет: смотрим манифест
            if let Some(manifest) = read_entry(&mut zip, "META-INF/MANIFEST.MF") {
                let text = String::from_utf8_lossy(&manifest);
                if let Some(v) = text.lines().find_map(|l| l.strip_prefix("Implementation-Version:")) {
                    let v = v.trim();
                    if !v.is_empty() && v != JAR_VERSION_PLACEHOLDER {
                        meta.version = v.to_string();
                    }
                }
            }
        }
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_jar(dir: &Path, name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (entry, body) in files {
            zip.start_file(*entry, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn disabled_names() {
        assert!(is_disabled("a.jar.disabled"));
        assert_eq!(enabled_name("a.jar.disabled"), "a.jar");
        assert!(is_mod_file("a.jar.disabled"));
        assert!(is_mod_file("A.JAR"));
        assert!(!is_mod_file("a.zip"));
    }

    #[test]
    fn fabric_with_raw_newline_and_modrinth_id() {
        let dir = tempfile::tempdir().unwrap();
        let jar = make_jar(dir.path(), "sodium.jar", &[(
            "fabric.mod.json",
            "{\"name\": \"Sodium\", \"version\": \"0.6.0\", \"description\": \"line1\nline2\", \"custom\": {\"modrinth\": \"AANobbMI\"}}",
        )]);
        let meta = read_meta(&jar);
        assert_eq!(meta.name, "Sodium");
        assert_eq!(meta.version, "0.6.0");
        assert_eq!(meta.modrinth_id.as_deref(), Some("AANobbMI"));
        let jar = make_jar(dir.path(), "x.jar", &[(
            "fabric.mod.json",
            r#"{"id": "Xaero", "contact": {"sources": "https://github.com/a/b", "issues": 5}}"#,
        )]);
        let meta = read_meta(&jar);
        assert_eq!((meta.ids, meta.urls), (vec!["xaero".to_string()], vec!["https://github.com/a/b".to_string()]));
    }

    #[test]
    fn forge_placeholder_falls_back_to_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let jar = make_jar(dir.path(), "jei.jar", &[
            ("META-INF/mods.toml", "[[mods]]\nmodId=\"jei\"\ndisplayName=\"JEI\"\nversion=\"${file.jarVersion}\"\n"),
            ("META-INF/MANIFEST.MF", "Manifest-Version: 1.0\r\nImplementation-Version: 15.2.0\r\n"),
        ]);
        let meta = read_meta(&jar);
        assert_eq!(meta.name, "JEI");
        assert_eq!(meta.version, "15.2.0");
        assert_eq!(meta.ids, ["jei"]);
    }

    #[test]
    fn broken_file_uses_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken-1.0.jar.disabled");
        std::fs::write(&path, b"not a zip").unwrap();
        assert_eq!(read_meta(&path).name, "broken-1.0");
    }
}
