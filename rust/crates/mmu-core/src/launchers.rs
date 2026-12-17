//! Поиск сборок во всех лаунчерах (перенос `launchers.py`): официальный Minecraft Launcher, Prism Launcher,
//! MultiMC, Modrinth App, CurseForge App и Legacy Launcher. Каждая найденная установка — готовая сборка
//! для списка: папка игры, версия игры, загрузчик и его версия.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::Profile;
use crate::detect;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Instance {
    pub name: String,
    pub game_dir: PathBuf,
    /// official / prism / multimc / modrinth / curseforge / legacy
    pub source: String,
    pub game_version: Option<String>,
    pub loader: Option<String>,
    pub loader_version: Option<String>,
    /// Установка официального лаунчера (ключ в launcher_profiles.json)
    pub launcher_id: String,
}

impl Instance {
    pub fn to_profile(&self, channel: &str) -> Profile {
        let has_meta = self.game_version.is_some() && self.loader.is_some();
        let mut profile = Profile {
            mods_path: self.game_dir.display().to_string(),
            game_version: self.game_version.clone().unwrap_or_default(),
            loader: self.loader.clone().unwrap_or_else(|| "fabric".into()),
            // Версии из метаданных лаунчера точнее автоопределения по папке versions
            manual_mode: has_meta && (self.source != "official" || !self.launcher_id.is_empty()),
            channel: channel.into(),
            source: self.source.clone(),
            loader_version: self.loader_version.clone().unwrap_or_default(),
            ..Default::default()
        };
        if !self.launcher_id.is_empty() {
            profile.extra.insert("launcher_id".into(), self.launcher_id.clone().into());
        }
        profile
    }
}

pub fn source_title(source: &str) -> &'static str {
    match source {
        "official" => "Minecraft Launcher",
        "prism" => "Prism Launcher",
        "multimc" => "MultiMC",
        "modrinth" => "Modrinth App",
        "curseforge" => "CurseForge",
        "legacy" => "Legacy Launcher",
        _ => tr!("Вручную"),
    }
}

pub fn appdata() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default()
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Версия загрузчика из id версии лаунчера: «fabric-loader-0.16.9-1.21.1» → 0.16.9.
pub fn loader_version_from_id(loader: &str, version_id: &str) -> Option<String> {
    let id = version_id.to_lowercase();
    let digits = |s: &str, extra: &[char]| -> String {
        s.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || extra.contains(c)).collect()
    };
    let found = match loader {
        "fabric" | "quilt" => {
            let rest = &id[id.find(&format!("{loader}-loader-"))? + loader.len() + 8..];
            // [\d.\w-]+ жадно до последнего «-»: версия загрузчика — всё до версии игры
            rest.rfind('-').map(|end| rest[..end].to_string())?
        }
        "neoforge" => digits(&id[id.find("neoforge-")? + 9..], &[]),
        "forge" => {
            let mut start = 0;
            let mut result = None;
            while let Some(pos) = id[start..].find("forge") {
                let at = start + pos;
                let before_ok = at == 0 || !id.as_bytes()[at - 1].is_ascii_lowercase();
                let rest = &id[at + 5..];
                let skip = digits(rest, &[]).len();
                if before_ok {
                    if let Some(tail) = rest[skip..].strip_prefix('-') {
                        let version = digits(tail, &[]);
                        if !version.is_empty() {
                            result = Some(version);
                            break;
                        }
                    }
                }
                start = at + 5;
            }
            result?
        }
        _ => return None,
    };
    (!found.is_empty()).then_some(found)
}

// --- Prism Launcher / MultiMC ---

pub fn prism_instances(root: &Path, source: &str) -> Vec<Instance> {
    let dir = crate::modpack::instances_root(root);
    let Ok(entries) = fs::read_dir(&dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let folder = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || folder.starts_with(['.', '_']) {
            continue;
        }
        let game_dir = [path.join("minecraft"), path.join(".minecraft")].into_iter().find(|p| p.is_dir());
        let pack = path.join("mmc-pack.json");
        let (Some(game_dir), true) = (game_dir, pack.is_file()) else { continue };
        let mut instance = Instance {
            name: detect::instance_name(&path),
            game_dir,
            source: source.into(),
            ..Default::default()
        };
        for component in read_json(&pack).and_then(|p| p["components"].as_array().cloned()).unwrap_or_default() {
            let version = component["version"].as_str().map(str::to_string);
            match component["uid"].as_str().unwrap_or("") {
                "net.minecraft" => instance.game_version = version,
                uid => {
                    if let Some(loader) = ["fabric", "quilt", "forge", "neoforge"].into_iter().find(|l| crate::modpack::loader_uid(l) == Some(uid)) {
                        instance.loader = Some(loader.into());
                        instance.loader_version = version;
                    }
                }
            }
        }
        out.push(instance);
    }
    out.sort_by_key(|i| i.name.to_lowercase());
    out
}

// --- Modrinth App ---

pub fn modrinth_instances(root: &Path) -> Vec<Instance> {
    let Ok(entries) = fs::read_dir(root.join("profiles")) else { return Vec::new() };
    let meta: BTreeMap<String, (String, String, String, String)> = crate::modrinth_app::read_profiles(root)
        .into_iter()
        .map(|(path, name, game, loader, version)| (path, (name, game, loader, version)))
        .collect();
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let folder = e.file_name().to_string_lossy().into_owned();
            let (name, game, loader, version) = meta.get(&folder).cloned().unwrap_or_default();
            let loader = loader.to_lowercase();
            Instance {
                name: some(&name).unwrap_or(folder),
                game_dir: e.path(),
                source: "modrinth".into(),
                game_version: some(&game),
                loader: some(&loader).filter(|l| l != "vanilla"),
                loader_version: some(&version),
                ..Default::default()
            }
        })
        .collect()
}

// --- CurseForge App ---

pub fn curseforge_instances(root: &Path) -> Vec<Instance> {
    let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let meta_path = entry.path().join("minecraftinstance.json");
        if !meta_path.is_file() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().into_owned();
        let mut instance = Instance { name: folder.clone(), game_dir: entry.path(), source: "curseforge".into(), ..Default::default() };
        if let Some(data) = read_json(&meta_path) {
            instance.name = data["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&folder).to_string();
            let base = &data["baseModLoader"];
            instance.game_version =
                base["minecraftVersion"].as_str().or(data["gameVersion"].as_str()).map(str::to_string);
            let loader_name = base["name"].as_str().unwrap_or("").to_lowercase(); // «forge-47.2.0», «fabric-0.15.0-1.20.1»
            if let Some(loader) = ["neoforge", "fabric", "quilt", "forge"].into_iter().find(|l| loader_name.starts_with(l)) {
                instance.loader = Some(loader.into());
                instance.loader_version = loader_name.split('-').nth(1).map(str::to_string);
            }
        }
        out.push(instance);
    }
    out
}

// --- Официальный лаунчер ---

/// Установки официального лаунчера с модами; без launcher_profiles.json — сама папка .minecraft.
pub fn official_instances(mc_dir: &Path) -> Vec<Instance> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let key = |p: &Path| p.to_string_lossy().to_lowercase().trim_end_matches(['\\', '/']).to_string();
    for item in crate::official::installations(mc_dir) {
        if seen.contains(&key(&item.game_dir)) || !item.game_dir.is_dir() {
            continue;
        }
        // Версии всегда лежат в versions самого .minecraft, даже если папка игры у установки своя
        let data = read_json(&mc_dir.join("versions").join(&item.version_id).join(format!("{}.json", item.version_id)));
        let loader = detect::loader_from_id(&item.version_id).map(|l| l.as_str().to_string());
        let game = detect::game_version_from_json(&data.unwrap_or_else(|| serde_json::json!({"id": item.version_id})));
        if loader.is_none() && !item.game_dir.join("mods").is_dir() {
            continue; // Ванильная установка — обновлять нечего
        }
        seen.insert(key(&item.game_dir));
        out.push(Instance {
            name: if item.name.is_empty() { "Minecraft".into() } else { item.name.clone() },
            game_dir: item.game_dir.clone(),
            source: "official".into(),
            game_version: game,
            loader_version: loader.as_deref().and_then(|l| loader_version_from_id(l, &item.version_id)),
            loader,
            launcher_id: item.id.clone(),
        });
    }
    if !seen.contains(&key(mc_dir)) && mc_dir.join("mods").is_dir() {
        let mut instance = Instance { name: "Minecraft (.minecraft)".into(), game_dir: mc_dir.into(), source: "official".into(), ..Default::default() };
        if let Some((game, loader, id)) = detect::best_version(mc_dir) {
            instance.loader_version = loader_version_from_id(loader.as_str(), &id);
            instance.game_version = Some(game);
            instance.loader = Some(loader.as_str().into());
        }
        out.push(instance);
    }
    out
}

// --- Legacy Launcher (legacylauncher.ru) ---

/// Папки установки Legacy Launcher из «Установки и удаления программ».
fn legacy_installs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ] {
        let mut command = std::process::Command::new("reg");
        command.args(["query", root, "/s"]);
        crate::process::no_window(&mut command);
        let Ok(output) = command.output() else { continue };
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        for block in text.split("\nHKEY_") {
            let value = |name: &str| -> String {
                block
                    .lines()
                    .map(str::trim)
                    .find(|l| l.starts_with(&format!("{name} ")))
                    .and_then(|l| l.split_once("REG_SZ").or_else(|| l.split_once("REG_EXPAND_SZ")))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default()
            };
            let legacy = value("DisplayName").to_lowercase().contains("legacy launcher") || value("Publisher") == "Legacy Launcher Team";
            let location = PathBuf::from(value("InstallLocation"));
            if legacy && location.is_dir() && !out.contains(&location) {
                out.push(location);
            }
        }
    }
    out
}

/// Файл .properties (Java): «ключ=значение» с экранированием «\:», «\\» и \uXXXX.
pub fn read_properties(path: &Path) -> BTreeMap<String, String> {
    let Ok(text) = fs::read_to_string(path) else { return BTreeMap::new() };
    let mut out = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', '!']) {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let mut result = String::new();
        let mut chars = value.trim().chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                result.push(c);
                continue;
            }
            match chars.next() {
                Some('u') => {
                    let code: String = chars.by_ref().take(4).collect();
                    if let Some(ch) = u32::from_str_radix(&code, 16).ok().and_then(char::from_u32) {
                        result.push(ch);
                    }
                }
                Some(other) => result.push(other),
                None => {}
            }
        }
        out.insert(key.trim().to_string(), result);
    }
    out
}

pub fn legacy_instances(appdata: &Path, installs: &[PathBuf]) -> Vec<Instance> {
    let mut configs: Vec<PathBuf> = installs.iter().map(|d| d.join("tl.properties")).collect();
    configs.push(appdata.join(".tlauncher").join("legacy.properties"));
    configs.retain(|c| c.is_file());
    configs.sort_by_key(|c| std::cmp::Reverse(fs::metadata(c).and_then(|m| m.modified()).ok()));
    let mut out: Vec<Instance> = Vec::new();
    let mut seen = HashSet::new();
    for config in configs {
        let props = read_properties(&config);
        let game_dir = props.get("minecraft.gamedir").map(PathBuf::from).unwrap_or_else(|| appdata.join(".minecraft"));
        if !game_dir.is_dir() || !seen.insert(game_dir.to_string_lossy().to_lowercase()) {
            continue;
        }
        let version_id = props.get("login.version").cloned().unwrap_or_default();
        let version_id = if version_id.starts_with("latest") { String::new() } else { version_id };
        let from_id = (!version_id.is_empty())
            .then(|| read_json(&game_dir.join("versions").join(&version_id).join(format!("{version_id}.json"))))
            .flatten()
            .map(|data| (detect::game_version_from_json(&data), detect::loader_from_id(&version_id), version_id.clone()));
        let (game, loader, id) = match from_id {
            Some(found) => found,
            None => match detect::best_version(&game_dir) {
                Some((game, loader, id)) => (Some(game), Some(loader), id),
                None => (None, None, String::new()),
            },
        };
        let folder = game_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        out.push(Instance {
            name: if out.is_empty() { "Legacy Launcher".into() } else { format!("Legacy Launcher ({folder})") },
            game_version: game,
            loader_version: loader.and_then(|l| loader_version_from_id(l.as_str(), &id)),
            loader: loader.map(|l| l.as_str().to_string()),
            game_dir,
            source: "legacy".into(),
            ..Default::default()
        });
    }
    out
}

/// Сборки во всех известных лаунчерах (без повторов по папке игры). Ванильные без mods пропускаются.
pub fn discover_instances() -> Vec<Instance> {
    let appdata = appdata();
    let found = [
        official_instances(&appdata.join(".minecraft")),
        prism_instances(&appdata.join("PrismLauncher"), "prism"),
        prism_instances(&appdata.join("MultiMC"), "multimc"),
        modrinth_instances(&appdata.join("ModrinthApp")),
        modrinth_instances(&appdata.join("com.modrinth.theseus")),
        curseforge_instances(&home().join("curseforge").join("minecraft").join("Instances")),
        legacy_instances(&appdata, &legacy_installs()),
    ];
    let mut seen = HashSet::new();
    found
        .into_iter()
        .flatten()
        .filter(|i| i.loader.is_some() || i.game_dir.join("mods").is_dir())
        .filter(|i| seen.insert(i.game_dir.to_string_lossy().to_lowercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn loader_versions() {
        assert_eq!(loader_version_from_id("fabric", "fabric-loader-0.16.9-1.21.1").as_deref(), Some("0.16.9"));
        assert_eq!(loader_version_from_id("quilt", "quilt-loader-0.26.4-beta.1-1.21").as_deref(), Some("0.26.4-beta.1"));
        assert_eq!(loader_version_from_id("forge", "1.20.1-forge-47.2.0").as_deref(), Some("47.2.0"));
        assert_eq!(loader_version_from_id("forge", "1.8.9-forge1.8.9-11.15.1.2318").as_deref(), Some("11.15.1.2318"));
        assert_eq!(loader_version_from_id("neoforge", "neoforge-21.1.77").as_deref(), Some("21.1.77"));
    }

    #[test]
    fn properties() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tl.properties");
        fs::write(&path, "# c\nminecraft.gamedir=C\\:\\\\Games\\\\MC\nname=\\u041f\n").unwrap();
        let props = read_properties(&path);
        assert_eq!(props["minecraft.gamedir"], r"C:\Games\MC");
        assert_eq!(props["name"], "П");
    }

    #[test]
    fn curseforge_and_prism() {
        let dir = tempfile::tempdir().unwrap();
        let cf = dir.path().join("cf");
        fs::create_dir_all(cf.join("Pack")).unwrap();
        fs::write(
            cf.join("Pack/minecraftinstance.json"),
            json!({"name": "Мой пак", "baseModLoader": {"minecraftVersion": "1.20.1", "name": "forge-47.2.0"}}).to_string(),
        )
        .unwrap();
        let found = curseforge_instances(&cf);
        assert_eq!(found[0].name, "Мой пак");
        assert_eq!(found[0].loader.as_deref(), Some("forge"));
        assert_eq!(found[0].loader_version.as_deref(), Some("47.2.0"));

        let prism = dir.path().join("prism");
        fs::create_dir_all(prism.join("instances/A/minecraft")).unwrap();
        fs::write(
            prism.join("instances/A/mmc-pack.json"),
            json!({"components": [{"uid": "net.minecraft", "version": "1.21.1"}, {"uid": "net.fabricmc.fabric-loader", "version": "0.16.9"}]}).to_string(),
        )
        .unwrap();
        let found = prism_instances(&prism, "prism");
        assert_eq!(found[0].loader_version.as_deref(), Some("0.16.9"));
        let profile = found[0].to_profile("release");
        assert!(profile.manual_mode);
        assert_eq!(profile.source, "prism");
    }
}
