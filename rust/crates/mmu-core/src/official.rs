//! Официальный Minecraft Launcher (перенос `official_launcher.py`): установки и загрузчики.
//!
//! Установки лаунчера записаны в `.minecraft/launcher_profiles.json`: название, версия (`lastVersionId`)
//! и своя папка игры (`gameDir`). Версии всегда лежат в `.minecraft/versions`.
//! Fabric и Quilt ставятся как их установщики: файл версии из справочника в `versions/<id>/<id>.json`
//! (рядом пустой `<id>.jar`). Forge и NeoForge — только своим установщиком, без окна, на подходящей Java.
//! Перед каждой правкой `launcher_profiles.json` сохраняется копия (последние пять).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::loaders::{self, FABRIC_META, QUILT_META};
use crate::process::{no_window, processes_running};

pub const PROFILES_FILE: &str = "launcher_profiles.json";
pub const PROCESSES: &[&str] = &["minecraftlauncher.exe", "minecraft.exe"];
const KEEP_BACKUPS: usize = 5;

pub const NEOFORGE_INSTALLER: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge/{v}/neoforge-{v}-installer.jar";
pub const FORGE_INSTALLER: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge/{g}-{v}/forge-{g}-{v}-installer.jar";

pub fn minecraft_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join(".minecraft")
}

pub fn profiles_path(mc_dir: &Path) -> PathBuf {
    mc_dir.join(PROFILES_FILE)
}

pub fn read_profiles(mc_dir: &Path) -> Result<Value> {
    let path = profiles_path(mc_dir);
    let data: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    if !data["profiles"].is_object() {
        bail!(tr!("Неизвестный формат файла {0}", path.display()));
    }
    Ok(data)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Installation {
    pub id: String,
    pub name: String,
    pub version_id: String,
    pub game_dir: PathBuf,
    pub last_used: String,
}

/// Установки лаунчера; недавние — первыми. «Последний выпуск» (всегда ванильная игра) пропускается.
pub fn installations(mc_dir: &Path) -> Vec<Installation> {
    let Ok(data) = read_profiles(mc_dir) else { return Vec::new() };
    let mut out: Vec<Installation> = data["profiles"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, p)| p.is_object())
        .filter_map(|(key, p)| {
            let version_id = p["lastVersionId"].as_str().unwrap_or("").to_string();
            let kind = p["type"].as_str().unwrap_or("");
            if matches!(kind, "latest-release" | "latest-snapshot") || version_id.starts_with("latest-") {
                return None;
            }
            Some(Installation {
                id: key.clone(),
                name: p["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&version_id).to_string(),
                game_dir: p["gameDir"].as_str().filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| mc_dir.to_path_buf()),
                last_used: p["lastUsed"].as_str().unwrap_or("").to_string(),
                version_id,
            })
        })
        .collect();
    out.sort_by(|a, b| b.last_used.cmp(&a.last_used));
    out
}

pub fn is_installer_loader(loader: &str) -> bool {
    matches!(loader, "forge" | "neoforge")
}

pub fn can_install(loader: Option<&str>) -> bool {
    matches!(loader, Some("fabric" | "quilt" | "forge" | "neoforge"))
}

/// id версии в папке versions: «fabric-loader-0.16.9-1.21.1», «1.20.1-forge-47.2.0», «neoforge-21.1.77».
pub fn version_id(loader: &str, game_version: &str, loader_version: &str) -> String {
    match loader {
        "forge" => format!("{game_version}-forge-{}", crate::modpack::forge_version(game_version, loader_version)),
        "neoforge" => format!("neoforge-{loader_version}"),
        "quilt" => format!("quilt-loader-{loader_version}-{game_version}"),
        _ => format!("fabric-loader-{loader_version}-{game_version}"),
    }
}

/// Пустой launcher_profiles.json: без него установщики Forge/NeoForge отказываются ставить.
pub fn ensure_profiles_file(mc_dir: &Path) -> Result<()> {
    let path = profiles_path(mc_dir);
    if !path.is_file() {
        fs::create_dir_all(mc_dir)?;
        fs::write(&path, json!({"profiles": {}, "settings": {}, "version": 3}).to_string())?;
    }
    Ok(())
}

fn version_dirs(mc_dir: &Path) -> HashSet<String> {
    fs::read_dir(mc_dir.join("versions"))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

fn version_json(mc_dir: &Path, id: &str) -> PathBuf {
    mc_dir.join("versions").join(id).join(format!("{id}.json"))
}

/// Ставит загрузчик нужной версии в versions/ (если ещё не стоит). Возвращает id версии для лаунчера.
pub fn install_loader(
    agent: &ureq::Agent,
    mc_dir: &Path,
    loader: &str,
    game_version: &str,
    loader_version: &str,
    progress: &dyn Fn(&str),
) -> Result<String> {
    if is_installer_loader(loader) {
        return install_with_installer(agent, mc_dir, loader, game_version, loader_version, progress);
    }
    let base = match loader {
        "fabric" => FABRIC_META,
        "quilt" => QUILT_META,
        other => bail!(tr!("{0} ставится только своим установщиком — поставьте его вручную.", other)),
    };
    let id = version_id(loader, game_version, loader_version);
    let json_path = version_json(mc_dir, &id);
    if !json_path.is_file() {
        progress(&tr!("Ставим {0} {1}…", loader, loader_version));
        let url = format!("{base}/versions/loader/{game_version}/{loader_version}/profile/json");
        let mut data: Value = agent.get(&url).call().with_context(|| tr!("справочник {0}", loader))?.into_json()?;
        if data["id"].as_str().is_none_or(str::is_empty) {
            bail!(tr!("Справочник {0} не знает версию {1} для Minecraft {2}", loader, loader_version, game_version));
        }
        data["id"] = id.clone().into();
        fs::create_dir_all(json_path.parent().unwrap_or(mc_dir))?;
        let tmp = json_path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&data)?)?;
        fs::rename(&tmp, &json_path)?;
    }
    let jar = json_path.with_extension("jar");
    if !jar.exists() {
        fs::write(jar, b"")?;
    }
    Ok(id)
}

/// id версии, которую поставил установщик: ожидаемый или новая папка в versions с именем загрузчика.
fn installed_id(mc_dir: &Path, expected: &str, before: &HashSet<String>, loader: &str) -> Option<String> {
    if version_json(mc_dir, expected).is_file() {
        return Some(expected.to_string());
    }
    let mut new: Vec<String> = version_dirs(mc_dir).difference(before).filter(|n| n.to_lowercase().contains(loader)).cloned().collect();
    new.sort();
    new.into_iter().next()
}

pub fn installer_url(loader: &str, game_version: &str, loader_version: &str) -> String {
    let version = if loader == "forge" { crate::modpack::forge_version(game_version, loader_version) } else { loader_version.to_string() };
    let template = if loader == "forge" { FORGE_INSTALLER } else { NEOFORGE_INSTALLER };
    template.replace("{g}", game_version).replace("{v}", &version)
}

fn install_with_installer(
    agent: &ureq::Agent,
    mc_dir: &Path,
    loader: &str,
    game_version: &str,
    loader_version: &str,
    progress: &dyn Fn(&str),
) -> Result<String> {
    let expected = version_id(loader, game_version, loader_version);
    if version_json(mc_dir, &expected).is_file() {
        return Ok(expected); // Уже стоит
    }
    let (minimum, maximum) = crate::java::required_java(game_version, Some(loader)).unwrap_or((17, None));
    let Some(java) = crate::java::find_java(minimum, maximum) else {
        bail!(tr!("Для установки {0} нужна Java {1} — её нет на компьютере. Запустите один раз Minecraft \
             Launcher (он скачает свою Java) или установите Java {1}, затем повторите.", loader, minimum));
    };
    ensure_profiles_file(mc_dir)?;
    let before = version_dirs(mc_dir);
    let work = std::env::temp_dir().join(format!("modupdater-loader-{}", &crate::modpack::random_hex()[..10]));
    fs::create_dir_all(&work)?;
    let result = (|| -> Result<(bool, String)> {
        let installer = work.join(format!("{loader}-installer.jar"));
        progress(&tr!("Скачиваем установщик {0} {1}…", loader, loader_version));
        loaders::download(agent, &installer_url(loader, game_version, loader_version), &installer)?;
        progress(&tr!("Ставим {0} {1} (установщик качает Minecraft и библиотеки)…", loader, loader_version));
        let mc_abs = std::path::absolute(mc_dir)?;
        let mut last = (false, String::new());
        // Старые и новые установщики называют ключ по-разному
        for option in ["--installClient", "--install-client"] {
            let mut command = Command::new(&java);
            command.arg("-jar").arg(&installer).arg(option).arg(&mc_abs).current_dir(&work);
            no_window(&mut command);
            let output = command.output().context(tr!("установщик не запустился"))?;
            let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            last = (output.status.success(), text);
            if !last.1.contains("not a recognized option") && !last.1.contains("UnrecognizedOption") {
                break;
            }
        }
        Ok(last)
    })();
    let _ = fs::remove_dir_all(&work);
    let (ok, output) = result?;
    match installed_id(mc_dir, &expected, &before, loader) {
        Some(id) if ok => Ok(id),
        _ => {
            let lines: Vec<&str> = output.trim().lines().collect();
            let tail = lines[lines.len().saturating_sub(6)..].join("\n");
            bail!(tr!("Установщик {0} завершился с ошибкой:\n{1}", loader, tail))
        }
    }
}

/// Запись launcher_profiles.json с копией прежнего файла. Возвращает путь копии.
pub(crate) fn write(mc_dir: &Path, data: &Value) -> Result<PathBuf> {
    let path = profiles_path(mc_dir);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%6f");
    let backup = mc_dir.join(format!("{PROFILES_FILE}.modupdater-{stamp}.bak"));
    fs::copy(&path, &backup)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(data)?)?;
    fs::rename(&tmp, &path)?;
    let prefix = format!("{PROFILES_FILE}.modupdater-");
    let mut old: Vec<PathBuf> = fs::read_dir(mc_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().map(|n| n.to_string_lossy()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bak")))
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(KEEP_BACKUPS);
    for path in old.into_iter().take(extra) {
        let _ = fs::remove_file(path);
    }
    Ok(backup)
}

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S.000Z").to_string()
}

/// Новая установка со своей папкой игры. Возвращает (id установки, копия файла).
pub fn add_installation(mc_dir: &Path, name: &str, version: &str, game_dir: &Path) -> Result<(String, PathBuf)> {
    ensure_profiles_file(mc_dir)?; // Лаунчер ещё ни разу не запускали
    let mut data = read_profiles(mc_dir)?;
    let key = crate::modpack::random_hex();
    let game_dir = std::path::absolute(game_dir)?;
    data["profiles"][&key] = json!({
        "name": name, "type": "custom", "created": now(), "lastUsed": now(), "icon": "Furnace",
        "lastVersionId": version, "gameDir": game_dir.display().to_string(),
    });
    let backup = write(mc_dir, &data)?;
    Ok((key, backup))
}

/// Убирает установку из списка лаунчера. None — установки уже нет.
pub fn remove_installation(mc_dir: &Path, key: &str) -> Result<Option<PathBuf>> {
    let Ok(mut data) = read_profiles(mc_dir) else { return Ok(None) };
    let profiles: &mut Map<String, Value> = data["profiles"].as_object_mut().context("profiles")?;
    if profiles.remove(key).is_none() {
        return Ok(None);
    }
    write(mc_dir, &data).map(Some)
}

/// Меняет версию установки. Возвращает путь копии файла (для отмены).
pub fn set_installation_version(mc_dir: &Path, key: &str, version: &str) -> Result<PathBuf> {
    let mut data = read_profiles(mc_dir)?;
    let profile = data["profiles"].get_mut(key).filter(|p| p.is_object());
    let Some(profile) = profile else { bail!(tr!("Установка не найдена в Minecraft Launcher — возможно, её удалили.")) };
    profile["lastVersionId"] = version.into();
    write(mc_dir, &data)
}

/// Делает установку последней запущенной: лаунчер откроется сразу с ней.
pub fn mark_last_used(mc_dir: &Path, key: &str) {
    let Ok(mut data) = read_profiles(mc_dir) else { return };
    if data["profiles"].get(key).is_some() {
        data["profiles"][key]["lastUsed"] = now().into();
        let path = profiles_path(mc_dir);
        let tmp = path.with_extension("json.tmp");
        if serde_json::to_string_pretty(&data).ok().and_then(|text| fs::write(&tmp, text).ok()).is_some() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn restore(mc_dir: &Path, backup: &Path) -> Result<()> {
    fs::copy(backup, profiles_path(mc_dir))?;
    Ok(())
}

/// Открыт ли Minecraft Launcher: при закрытии он сохраняет свои установки и может затереть наши изменения.
pub fn launcher_running() -> bool {
    processes_running(PROCESSES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_urls() {
        assert_eq!(version_id("fabric", "1.21.1", "0.16.9"), "fabric-loader-0.16.9-1.21.1");
        assert_eq!(version_id("forge", "1.20.1", "1.20.1-47.2.0"), "1.20.1-forge-47.2.0");
        assert_eq!(version_id("neoforge", "1.21.1", "21.1.77"), "neoforge-21.1.77");
        assert_eq!(
            installer_url("forge", "1.20.1", "47.2.0"),
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.20.1-47.2.0/forge-1.20.1-47.2.0-installer.jar"
        );
    }

    #[test]
    fn installations_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mc = dir.path();
        fs::write(
            profiles_path(mc),
            json!({"profiles": {
                "a": {"name": "Последний", "type": "latest-release", "lastVersionId": "latest-release"},
                "b": {"name": "Fabric", "lastVersionId": "fabric-loader-0.16.9-1.21.1", "lastUsed": "2024-01-01T00:00:00.000Z"}
            }})
            .to_string(),
        )
        .unwrap();
        let list = installations(mc);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].game_dir, mc);
        let (key, backup) = add_installation(mc, "Сборка", "fabric-loader-0.16.9-1.21.1", &mc.join("modpacks/x")).unwrap();
        assert!(backup.is_file());
        let list = installations(mc);
        assert_eq!(list[0].id, key);
        set_installation_version(mc, &key, "1.21.1").unwrap();
        assert_eq!(installations(mc)[0].version_id, "1.21.1");
        assert!(remove_installation(mc, &key).unwrap().is_some());
        assert_eq!(installations(mc).len(), 1);
    }
}
