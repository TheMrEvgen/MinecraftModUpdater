//! Настройки и сборки (профили). Формат тот же, что у Python-версии (`config.py`).
//!
//! Alpha хранит свой файл (`%LOCALAPPDATA%\MinecraftModUpdater\alpha\config.json`), чтобы не испортить настройки
//! основной версии. При первом запуске туда копируются настройки Python-версии. Неизвестные Rust-версии поля
//! сохраняются как есть.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{Channel, Loader};

pub const APP_NAME: &str = "MinecraftModUpdater";

fn default_game_version() -> String {
    "1.21.11".into()
}
fn default_loader() -> String {
    "fabric".into()
}
fn default_channel() -> String {
    "beta".into()
}
fn default_source() -> String {
    "manual".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    /// Папка игры (в ней mods, shaderpacks…). Историческое имя поля из Python-версии.
    #[serde(default)]
    pub mods_path: String,
    #[serde(default = "default_game_version")]
    pub game_version: String,
    #[serde(default = "default_loader")]
    pub loader: String,
    #[serde(default)]
    pub manual_mode: bool,
    #[serde(default = "default_channel")]
    pub channel: String,
    /// Откуда сборка: manual, prism, official, modrinth, curseforge…
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default)]
    pub loader_version: String,
    /// Закреплённые версии: ключ мода (project_id или имя файла) → версия
    #[serde(default)]
    pub pinned: IndexMap<String, String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Profile {
    fn default() -> Self {
        serde_json::from_value(Value::Object(Map::new())).unwrap()
    }
}

impl Profile {
    pub fn game_dir(&self) -> PathBuf {
        PathBuf::from(&self.mods_path)
    }

    pub fn loader(&self) -> Loader {
        self.loader.parse().unwrap_or(Loader::Fabric)
    }

    pub fn channel(&self) -> Channel {
        self.channel.parse().unwrap_or_default()
    }

    pub fn source_title(&self) -> &str {
        match self.source.as_str() {
            "prism" => "Prism",
            "multimc" => "MultiMC",
            "official" => "Minecraft Launcher",
            "modrinth" => "Modrinth App",
            "curseforge" => "CurseForge",
            "legacy" => "Legacy Launcher",
            "atlauncher" => "ATLauncher",
            "gdlauncher" => "GDLauncher",
            _ => tr!("Вручную"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub current_profile: String,
    #[serde(default)]
    pub profiles: IndexMap<String, Profile>,
    #[serde(default)]
    pub settings: Map<String, Value>,
    #[serde(default)]
    pub mod_notes: IndexMap<String, String>,
    #[serde(default)]
    pub favorites: Vec<String>,
    #[serde(default)]
    pub mod_tags: IndexMap<String, Vec<String>>,
    #[serde(default)]
    pub hidden_instances: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_theme() -> String {
    "system".into()
}

impl Default for Config {
    fn default() -> Self {
        let mut config: Config = serde_json::from_value(Value::Object(Map::new())).unwrap();
        config.normalize();
        config
    }
}

/// Папка данных Python-версии: `%LOCALAPPDATA%\MinecraftModUpdater`.
pub fn python_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(APP_NAME))
}

/// Папка данных alpha-версии.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MODUPDATER_ALPHA_DIR") {
        return PathBuf::from(dir); // Для тестов и песочниц
    }
    python_data_dir().unwrap_or_else(|| PathBuf::from(".")).join("alpha")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn cache_dir() -> PathBuf {
    data_dir().join("cache")
}

impl Config {
    /// Приводит к актуальному виду: хотя бы одна сборка, текущая существует.
    pub fn normalize(&mut self) {
        if self.profiles.is_empty() {
            self.profiles.insert("Default".into(), Profile::default());
        }
        if !self.profiles.contains_key(&self.current_profile) {
            self.current_profile = self.profiles.keys().next().cloned().unwrap_or_default();
        }
    }

    pub fn load_from(path: &Path) -> Result<Config> {
        let raw = fs::read(path).with_context(|| tr!("не читается {0}", path.display()))?;
        let mut config: Config = serde_json::from_slice(&raw).with_context(|| tr!("повреждён {0}", path.display()))?;
        config.normalize();
        Ok(config)
    }

    /// Настройки alpha; при первом запуске — копия настроек Python-версии.
    pub fn load() -> Config {
        let path = config_path();
        if let Ok(config) = Config::load_from(&path) {
            return config;
        }
        let imported = python_data_dir()
            .map(|d| d.join("config.json"))
            .filter(|p| p.is_file() && std::env::var_os("MODUPDATER_ALPHA_DIR").is_none())
            .and_then(|p| Config::load_from(&p).ok());
        let config = imported.unwrap_or_default();
        let _ = config.save_to(&path);
        config
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&config_path())
    }

    pub fn profile(&self) -> &Profile {
        &self.profiles[&self.current_profile]
    }

    pub fn profile_mut(&mut self) -> &mut Profile {
        self.profiles.get_mut(&self.current_profile).expect(tr!("текущая сборка"))
    }

    pub fn setting_bool(&self, key: &str, default: bool) -> bool {
        self.settings.get(key).and_then(Value::as_bool).unwrap_or(default)
    }

    pub fn setting_i64(&self, key: &str, default: i64) -> i64 {
        self.settings.get(key).and_then(Value::as_i64).unwrap_or(default)
    }

    pub fn set_setting(&mut self, key: &str, value: impl Into<Value>) {
        self.settings.insert(key.to_string(), value.into());
    }

    /// Свободное имя сборки: «Имя», «Имя (2)»…
    pub fn unique_name(&self, base: &str) -> String {
        let base = if base.trim().is_empty() { tr!("Сборка") } else { base.trim() };
        if !self.profiles.contains_key(base) {
            return base.to_string();
        }
        (2..).map(|i| format!("{base} ({i})")).find(|n| !self.profiles.contains_key(n)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_config_roundtrip_keeps_unknown_fields() {
        let raw = r#"{"theme":"dark","current_profile":"B","profiles":{
            "A":{"mods_path":"C:\\a","game_version":"1.21.1","loader":"fabric","channel":"release","source":"prism","presets":{}},
            "B":{"mods_path":"C:\\b","loader":"neoforge","pinned":{"AANobbMI":"0.6.0"}}},
            "settings":{"auto_check":false,"columns":["description"]},"mod_notes":{"x":"note"},
            "favorites":["x"],"window":{"geometry":"abc"},"last_seen":{}}"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, raw).unwrap();
        let mut config = Config::load_from(&path).unwrap();
        assert_eq!(config.profiles.keys().collect::<Vec<_>>(), ["A", "B"], "порядок сборок сохраняется");
        assert_eq!(config.profile().loader(), Loader::NeoForge);
        assert_eq!(config.profile().game_version, "1.21.11", "недостающие поля — по умолчанию");
        assert_eq!(config.profile().pinned["AANobbMI"], "0.6.0");
        assert!(!config.setting_bool("auto_check", true));
        config.profile_mut().game_version = "26.4".into();
        config.save_to(&path).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["window"]["geometry"], "abc");
        assert_eq!(saved["profiles"]["A"]["presets"], serde_json::json!({}));
        assert_eq!(saved["profiles"]["B"]["game_version"], "26.4");
    }

    #[test]
    fn defaults_and_names() {
        let config = Config::default();
        assert_eq!(config.current_profile, "Default");
        assert_eq!(config.unique_name("Default"), "Default (2)");
        assert_eq!(config.unique_name(" "), "Сборка");
    }
}
