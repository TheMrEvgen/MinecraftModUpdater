//! Где папка mods и какая в сборке игра и загрузчик.
//!
//! Prism/MultiMC — по `mmc-pack.json` экземпляра; остальные лаунчеры — по json-файлам в `versions`
//! (перенос `game_detection.detect_game_versions`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::model::Loader;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub mods_dir: PathBuf,
    pub game_version: Option<String>,
    pub loader: Option<Loader>,
}

/// Версии игры: старый формат 1.x.y и «годовой» 26.x / 26.x.y.
fn game_version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|[^\d.])((?:1\.\d+(?:\.\d+)?|[2-9]\d\.\d+(?:\.\d+)?))").unwrap())
}

/// Загрузчик по id версии. Без букв вокруг: «forge» не путается с «neoforge».
pub fn loader_from_id(version_id: &str) -> Option<Loader> {
    let id = version_id.to_ascii_lowercase();
    let bytes = id.as_bytes();
    for loader in [Loader::Fabric, Loader::NeoForge, Loader::Forge, Loader::Quilt] {
        let name = loader.as_str();
        let mut start = 0;
        while let Some(pos) = id[start..].find(name) {
            let at = start + pos;
            let before = at.checked_sub(1).map(|i| bytes[i].is_ascii_lowercase()).unwrap_or(false);
            let after = bytes.get(at + name.len()).map(|b| b.is_ascii_lowercase()).unwrap_or(false);
            if !before && !after {
                return Some(loader);
            }
            start = at + 1;
        }
    }
    None
}

fn last_game_version(text: &str) -> Option<String> {
    game_version_re().captures_iter(text).last().map(|c| c[1].to_string())
}

/// Версия игры из json-файла версии лаунчера.
pub fn game_version_from_json(data: &Value) -> Option<String> {
    if let Some(libs) = data.get("libraries").and_then(Value::as_array) {
        for lib in libs {
            let name = lib.get("name").and_then(Value::as_str).unwrap_or("");
            if let Some(v) = name.strip_prefix("net.minecraft:client:").or_else(|| name.strip_prefix("com.mojang:minecraft:")) {
                let v = v.split('-').next().unwrap_or(v);
                if last_game_version(v).as_deref() == Some(v) {
                    return Some(v.to_string());
                }
            }
        }
    }
    for key in ["inheritsFrom", "jar"] {
        if let Some(v) = data.get(key).and_then(Value::as_str).and_then(|s| game_version_re().captures(s)) {
            return Some(v[1].to_string());
        }
    }
    data.get("id").and_then(Value::as_str).and_then(last_game_version)
}

fn from_mmc_pack(instance: &Path) -> Option<(Option<String>, Option<Loader>)> {
    let raw = fs::read(instance.join("mmc-pack.json")).ok()?;
    let pack: Value = serde_json::from_slice(&raw).ok()?;
    let mut game = None;
    let mut loader = None;
    for component in pack.get("components")?.as_array()? {
        let uid = component.get("uid").and_then(Value::as_str).unwrap_or("");
        let version = component.get("version").and_then(Value::as_str).map(str::to_string);
        match uid {
            "net.minecraft" => game = version,
            "net.fabricmc.fabric-loader" => loader = Some(Loader::Fabric),
            "org.quiltmc.quilt-loader" => loader = Some(Loader::Quilt),
            "net.minecraftforge" => loader = Some(Loader::Forge),
            "net.neoforged" => loader = Some(Loader::NeoForge),
            _ => {}
        }
    }
    Some((game, loader))
}

/// Самая свежая установка из `versions` (по времени изменения папки).
fn from_versions_dir(game_dir: &Path) -> Option<(String, Loader)> {
    best_version(game_dir).map(|(g, l, _)| (g, l))
}

/// Самая свежая установка с загрузчиком из `versions`: (версия игры, загрузчик, id версии).
pub fn best_version(game_dir: &Path) -> Option<(String, Loader, String)> {
    let mut best: Option<(std::time::SystemTime, String, Loader, String)> = None;
    for dir in fs::read_dir(game_dir.join("versions")).ok()?.filter_map(|e| e.ok()) {
        if !dir.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let modified = dir.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        for file in fs::read_dir(dir.path()).into_iter().flatten().filter_map(|e| e.ok()) {
            if file.path().extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = fs::read(file.path()) else { continue };
            let Ok(data) = serde_json::from_slice::<Value>(&raw) else { continue };
            let id = data.get("id").and_then(Value::as_str).unwrap_or("");
            if let (Some(game), Some(loader)) = (game_version_from_json(&data), loader_from_id(id)) {
                if best.as_ref().map(|b| modified > b.0).unwrap_or(true) {
                    best = Some((modified, game, loader, id.to_string()));
                }
            }
        }
    }
    best.map(|(_, g, l, id)| (g, l, id))
}

/// Понимает и папку игры, и саму папку mods, и папку экземпляра Prism.
pub fn detect(path: &Path) -> Detected {
    let is_mods = path.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case("mods")).unwrap_or(false);
    let mut game_dir = if is_mods { path.parent().unwrap_or(path).to_path_buf() } else { path.to_path_buf() };
    // Экземпляр Prism: игра внутри .minecraft или minecraft
    if game_dir.join("mmc-pack.json").is_file() {
        for inner in [".minecraft", "minecraft"] {
            if game_dir.join(inner).is_dir() {
                game_dir = game_dir.join(inner);
                break;
            }
        }
    }
    let mods_dir = if is_mods { path.to_path_buf() } else { game_dir.join("mods") };

    let instance = game_dir.parent().filter(|p| p.join("mmc-pack.json").is_file());
    if let Some((game, loader)) = instance.and_then(from_mmc_pack) {
        if game.is_some() || loader.is_some() {
            return Detected { mods_dir, game_version: game, loader };
        }
    }
    match from_versions_dir(&game_dir) {
        Some((game, loader)) => Detected { mods_dir, game_version: Some(game), loader: Some(loader) },
        None => Detected { mods_dir, game_version: None, loader: None },
    }
}

/// Название экземпляра из `instance.cfg` (`[General]` → `name=`), иначе имя папки.
pub fn instance_name(dir: &Path) -> String {
    let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Ok(text) = fs::read_to_string(dir.join("instance.cfg")) else { return folder };
    let mut in_general = true; // У старых файлов нет заголовка [General]
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_general = line.eq_ignore_ascii_case("[General]");
        } else if let Some(name) = line.strip_prefix("name=").filter(|_| in_general) {
            if !name.trim().is_empty() {
                return name.trim().to_string();
            }
        }
    }
    folder
}

/// Экземпляры Prism Launcher (и MultiMC в стандартном месте): (название, папка), по алфавиту.
pub fn prism_instances() -> Vec<(String, PathBuf)> {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(appdata).join("PrismLauncher").join("instances"));
    }
    let mut out: Vec<(String, PathBuf)> = roots
        .iter()
        .filter_map(|root| fs::read_dir(root).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("mmc-pack.json").is_file())
        .map(|p| (instance_name(&p), p))
        .collect();
    out.sort_by_key(|(name, _)| name.to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn instance_name_from_cfg() {
        let dir = tempfile::tempdir().unwrap();
        let inst = dir.path().join("folder");
        fs::create_dir(&inst).unwrap();
        assert_eq!(instance_name(&inst), "folder");
        fs::write(inst.join("instance.cfg"), "[General]\nInstanceType=OneSix\nname=Моя сборка\n[Other]\nname=x\n").unwrap();
        assert_eq!(instance_name(&inst), "Моя сборка");
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn loader_names() {
        assert_eq!(loader_from_id("1.20.1-forge-47.2.0"), Some(Loader::Forge));
        assert_eq!(loader_from_id("neoforge-21.1.262"), Some(Loader::NeoForge));
        assert_eq!(loader_from_id("fabric-loader-0.16.9-1.21.1"), Some(Loader::Fabric));
        assert_eq!(loader_from_id("1.8.9-forge1.8.9-11.15.1.2318"), Some(Loader::Forge));
        assert_eq!(loader_from_id("1.21.1"), None);
    }

    #[test]
    fn game_versions_from_json() {
        assert_eq!(game_version_from_json(&json!({"inheritsFrom": "1.21.1", "id": "x"})).as_deref(), Some("1.21.1"));
        assert_eq!(game_version_from_json(&json!({"id": "fabric-loader-0.17.2-26.4"})).as_deref(), Some("26.4"));
        assert_eq!(
            game_version_from_json(&json!({"libraries": [{"name": "net.minecraft:client:1.20.1-20230612.114412"}]})).as_deref(),
            Some("1.20.1")
        );
    }

    #[test]
    fn prism_instance() {
        let dir = tempfile::tempdir().unwrap();
        let inst = dir.path();
        fs::create_dir_all(inst.join(".minecraft/mods")).unwrap();
        fs::write(inst.join("mmc-pack.json"), json!({"components": [
            {"uid": "net.minecraft", "version": "1.21.1"},
            {"uid": "net.fabricmc.fabric-loader", "version": "0.16.9"}
        ]}).to_string()).unwrap();
        for path in [inst.to_path_buf(), inst.join(".minecraft"), inst.join(".minecraft/mods")] {
            let d = detect(&path);
            assert_eq!(d.mods_dir, inst.join(".minecraft").join("mods"), "{path:?}");
            assert_eq!(d.game_version.as_deref(), Some("1.21.1"));
            assert_eq!(d.loader, Some(Loader::Fabric));
        }
    }
}
