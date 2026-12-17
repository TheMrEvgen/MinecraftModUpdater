//! Версия Minecraft и загрузчика в самой сборке лаунчера (`launcher_pack.py`): mmc-pack.json Prism Launcher /
//! MultiMC и установка официального Minecraft Launcher. Перед записью делается копия файла — изменение можно отменить.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::config::Profile;
use crate::official;
use crate::process::processes_running;

pub const PACK_NAME: &str = "mmc-pack.json";
pub const META: &str = "https://meta.prismlauncher.org/v1";
pub const MINECRAFT: &str = "net.minecraft";
pub const INTERMEDIARY: &str = "net.fabricmc.intermediary";
pub const PROCESSES: &[&str] = &["prismlauncher.exe", "multimc.exe"];

pub fn loader_uid(loader: &str) -> Option<&'static str> {
    match loader {
        "fabric" => Some("net.fabricmc.fabric-loader"),
        "quilt" => Some("org.quiltmc.quilt-loader"),
        "forge" => Some("net.minecraftforge"),
        "neoforge" => Some("net.neoforged"),
        _ => None,
    }
}

/// mmc-pack.json сборки: в папке экземпляра (родитель папки игры) или в самой папке.
pub fn pack_file(game_dir: &Path) -> Option<PathBuf> {
    if game_dir.as_os_str().is_empty() {
        return None;
    }
    [game_dir.parent().map(|p| p.join(PACK_NAME)), Some(game_dir.join(PACK_NAME))].into_iter().flatten().find(|p| p.is_file())
}

pub fn read(path: &Path) -> Result<Value> {
    let raw = fs::read(path).with_context(|| tr!("не читается {0}", path.display()))?;
    let data: Value = serde_json::from_slice(&raw).with_context(|| tr!("повреждён {0}", path.display()))?;
    if !data["components"].is_array() {
        bail!(tr!("Неизвестный формат файла сборки лаунчера: {0}", path.display()));
    }
    Ok(data)
}

/// (версия Minecraft, загрузчик, версия загрузчика) по файлу сборки.
pub fn versions(path: &Path) -> Result<(Option<String>, Option<String>, Option<String>)> {
    let data = read(path)?;
    let version = |uid: &str| component(&data, uid).and_then(|c| c["version"].as_str()).map(str::to_string);
    let game = version(MINECRAFT);
    for loader in ["fabric", "quilt", "forge", "neoforge"] {
        if component(&data, loader_uid(loader).unwrap_or_default()).is_some() {
            return Ok((game, Some(loader.to_string()), version(loader_uid(loader).unwrap_or_default())));
        }
    }
    Ok((game, None, None))
}

fn component<'a>(data: &'a Value, uid: &str) -> Option<&'a Value> {
    data["components"].as_array()?.iter().find(|c| c["uid"] == uid)
}

fn component_mut<'a>(data: &'a mut Value, uid: &str) -> Option<&'a mut Value> {
    data["components"].as_array_mut()?.iter_mut().find(|c| c["uid"] == uid)
}

fn set(component: &mut Value, version: &str) {
    component["version"] = version.into();
    if component.get("cachedVersion").is_some() {
        component["cachedVersion"] = version.into();
    }
}

/// Копия файла рядом: `<файл>.modupdater-<время>.bak`.
pub fn backup(path: &Path) -> Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    let copy = PathBuf::from(format!("{}.modupdater-{stamp}.bak", path.display()));
    fs::copy(path, &copy).with_context(|| tr!("не копируется {0}", path.display()))?;
    Ok(copy)
}

/// Запись с копией прежнего файла. Возвращает путь копии.
fn write(path: &Path, data: &Value) -> Result<PathBuf> {
    let copy = backup(path)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(data)?)?;
    fs::rename(&tmp, path)?;
    Ok(copy)
}

/// Вернуть файл из копии (кнопка «Отменить»).
pub fn restore(path: &Path, copy: &Path) -> Result<()> {
    fs::copy(copy, path)?;
    Ok(())
}

pub fn set_loader_version(path: &Path, loader: &str, version: &str) -> Result<PathBuf> {
    let mut data = read(path)?;
    let Some(component) = component_mut(&mut data, loader_uid(loader).unwrap_or_default()) else {
        bail!(tr!("В сборке лаунчера нет загрузчика {0}", loader));
    };
    set(component, version);
    if let Some(map) = component.as_object_mut() {
        map.remove("cachedRequires"); // Лаунчер пересчитает требования новой версии сам
    }
    write(path, &data)
}

/// Требования версии компонента из справочника Prism: [{"uid", "suggests"|"equals"}].
pub fn fetch_requires(agent: &ureq::Agent, uid: &str, version: &str) -> Result<Vec<Value>> {
    let data: Value = agent.get(&format!("{META}/{uid}/{version}.json")).call().with_context(|| tr!("справочник Prism: {0} {1}", uid, version))?.into_json()?;
    if !data.is_object() {
        bail!(tr!("справочник Prism вернул непонятный ответ для {0} {1}", uid, version));
    }
    Ok(data["requires"].as_array().cloned().unwrap_or_default())
}

/// Новая версия Minecraft: сам Minecraft, его библиотеки (LWJGL), intermediary и загрузчик.
pub fn set_game_version(agent: &ureq::Agent, path: &Path, game_version: &str, loader: Option<&str>, loader_version: Option<&str>) -> Result<PathBuf> {
    let mut data = read(path)?;
    if component(&data, MINECRAFT).is_none() {
        bail!(tr!("В сборке лаунчера нет Minecraft"));
    }
    let requires = fetch_requires(agent, MINECRAFT, game_version)?; // Заодно проверяет, что такая версия есть
    if let Some(minecraft) = component_mut(&mut data, MINECRAFT) {
        set(minecraft, game_version);
        minecraft["cachedRequires"] = Value::Array(requires.clone());
    }
    for need in &requires {
        let Some(version) = need["equals"].as_str().or(need["suggests"].as_str()) else { continue };
        let uid = need["uid"].as_str().unwrap_or_default();
        match component_mut(&mut data, uid) {
            Some(c) => set(c, version),
            None => {
                if let Some(list) = data["components"].as_array_mut() {
                    list.insert(0, json!({"uid": uid, "version": version, "dependencyOnly": true}));
                }
            }
        }
    }
    if let Some(intermediary) = component_mut(&mut data, INTERMEDIARY) {
        set(intermediary, game_version); // Fabric и Quilt: intermediary всегда совпадает с версией игры
    }
    if let (Some(loader), Some(version)) = (loader, loader_version) {
        if let Some(c) = component_mut(&mut data, loader_uid(loader).unwrap_or_default()) {
            set(c, version);
            if let Some(map) = c.as_object_mut() {
                map.remove("cachedRequires");
            }
        }
    }
    write(path, &data)
}

/// Где программа сама меняет версии игры и загрузчика.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// Сборка Prism Launcher / MultiMC: путь к mmc-pack.json
    Pack(PathBuf),
    /// Установка Minecraft Launcher: папка .minecraft и ключ установки
    Official(PathBuf, String),
}

impl Target {
    pub fn title(&self, profile: &Profile) -> &'static str {
        match (self, profile.source.as_str()) {
            (Target::Official(..), _) => "Minecraft Launcher",
            (_, "multimc") => "MultiMC",
            _ => "Prism Launcher",
        }
    }
}

/// Цель для сборки: файл Prism/MultiMC или установка Minecraft Launcher. None — только вручную в лаунчере.
pub fn target(profile: &Profile) -> Option<Target> {
    if let Some(pack) = pack_file(&profile.game_dir()) {
        return Some(Target::Pack(pack));
    }
    let key = profile.extra.get("launcher_id").and_then(Value::as_str).filter(|k| !k.is_empty())?;
    (profile.source == "official" && official::can_install(Some(profile.loader.as_str())))
        .then(|| Target::Official(official::minecraft_dir(), key.to_string()))
}

/// Новая версия игры и/или загрузчика в лаунчере (нужна сеть). Возвращает копию для `undo`.
pub fn change_versions(
    agent: &ureq::Agent,
    target: &Target,
    current_game: &str,
    game_version: &str,
    loader: &str,
    loader_version: &str,
    progress: &dyn Fn(&str),
) -> Result<PathBuf> {
    match target {
        Target::Pack(path) if game_version != current_game => {
            set_game_version(agent, path, game_version, Some(loader), Some(loader_version).filter(|v| !v.is_empty()))
        }
        Target::Pack(path) => set_loader_version(path, loader, loader_version),
        Target::Official(mc_dir, key) => {
            if loader_version.is_empty() {
                bail!(tr!("Не удалось узнать версию загрузчика {0} для Minecraft {1}", loader, game_version));
            }
            let id = official::install_loader(agent, mc_dir, loader, game_version, loader_version, progress)?;
            official::set_installation_version(mc_dir, key, &id)
        }
    }
}

pub fn undo(target: &Target, copy: &Path) -> Result<()> {
    match target {
        Target::Pack(path) => restore(path, copy),
        Target::Official(mc_dir, _) => official::restore(mc_dir, copy),
    }
}

/// Открыт ли лаунчер сборки: открытый лаунчер может вернуть старые настройки, сохраняя сборку.
pub fn launcher_running(profile: &Profile) -> bool {
    if profile.source == "official" {
        official::launcher_running()
    } else {
        processes_running(PROCESSES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(dir: &Path) -> PathBuf {
        let path = dir.join(PACK_NAME);
        let data = json!({"formatVersion": 1, "components": [
            {"uid": "org.lwjgl3", "version": "3.3.1", "dependencyOnly": true},
            {"uid": MINECRAFT, "version": "1.21.1", "cachedVersion": "1.21.1"},
            {"uid": INTERMEDIARY, "version": "1.21.1"},
            {"uid": "net.fabricmc.fabric-loader", "version": "0.16.0", "cachedRequires": [{"uid": INTERMEDIARY}]}
        ]});
        fs::write(&path, data.to_string()).unwrap();
        path
    }

    #[test]
    fn loader_version_is_changed_with_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = pack(dir.path());
        assert_eq!(versions(&path).unwrap(), (Some("1.21.1".into()), Some("fabric".into()), Some("0.16.0".into())));
        let copy = set_loader_version(&path, "fabric", "0.17.2").unwrap();
        let data = read(&path).unwrap();
        let loader = component(&data, "net.fabricmc.fabric-loader").unwrap();
        assert_eq!(loader["version"], "0.17.2");
        assert!(loader.get("cachedRequires").is_none());
        restore(&path, &copy).unwrap();
        assert_eq!(versions(&path).unwrap().2.as_deref(), Some("0.16.0"));
        assert!(set_loader_version(&path, "forge", "1").is_err());
    }

    #[test]
    fn pack_is_found_next_to_game_folder() {
        let dir = tempfile::tempdir().unwrap();
        pack(dir.path());
        let game = dir.path().join("minecraft");
        fs::create_dir_all(&game).unwrap();
        assert_eq!(pack_file(&game), Some(dir.path().join(PACK_NAME)));
        let profile = Profile { mods_path: game.display().to_string(), source: "prism".into(), ..Profile::default() };
        assert_eq!(target(&profile), Some(Target::Pack(dir.path().join(PACK_NAME))));
    }
}
