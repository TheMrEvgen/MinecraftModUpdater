//! Настройки и сборки (профили). Формат тот же, что у Python-версии (`config.py`).
//!
//! Бета и стабильные выпуски работают в общей с Python-версией папке `%LOCALAPPDATA%\MinecraftModUpdater`:
//! после перехода на Rust-версию ничего переносить не нужно, а вернувшись на Python-версию, человек увидит те же сборки.
//! Alpha хранит свой файл (`…\alpha\config.json`), чтобы не испортить настройки основной версии; при первом
//! запуске туда копируются настройки Python-версии, а первый запуск беты забирает из alpha то, чего нет в общей папке.
//! Неизвестные Rust-версии поля сохраняются как есть.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{Channel, Loader};

pub const APP_NAME: &str = "MinecraftModUpdater";
/// Отметка: сборки из alpha уже забраны (`settings.alpha_imported`).
const ALPHA_IMPORTED: &str = "alpha_imported";
/// Ручные связи с GitHub (`github_source.LINKS_FILE`) — в папке данных.
pub const GITHUB_LINKS: &str = "github_links.json";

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

/// Папка данных задана переменной окружения (песочница, тесты): с настоящими папками ничего не делаем.
pub fn sandboxed() -> bool {
    std::env::var_os("MODUPDATER_DATA_DIR").is_some() || std::env::var_os("MODUPDATER_ALPHA_DIR").is_some()
}

/// Это alpha-выпуск: настройки отдельно от основной версии.
pub fn is_alpha_build() -> bool {
    crate::VERSION.contains("-alpha")
}

/// Папка данных alpha-версии (и прежняя — для переноса из неё).
pub fn alpha_data_dir() -> Option<PathBuf> {
    python_data_dir().map(|d| d.join("alpha"))
}

/// Папка данных: общая с Python-версией, у alpha — своя.
/// Признак файла экспорта настроек (общий с Python-версией)
pub const EXPORT_FORMAT: &str = "minecraft-mod-updater-settings";

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MODUPDATER_DATA_DIR").or_else(|| std::env::var_os("MODUPDATER_ALPHA_DIR")) {
        return PathBuf::from(dir); // Для тестов и песочниц
    }
    let base = python_data_dir().unwrap_or_else(|| PathBuf::from("."));
    if is_alpha_build() {
        base.join("alpha")
    } else {
        base
    }
}

static FIRST_RUN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Настроек не было до этого запуска (первое чтение — в [`Config::load`]).
pub fn first_run() -> bool {
    FIRST_RUN.get().copied().unwrap_or(false)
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

    /// Настройки программы. Первый запуск alpha — копия настроек Python-версии; первый запуск беты или
    /// стабильной — плюс сборки и связи с GitHub, заведённые в alpha.
    pub fn load() -> Config {
        let path = config_path();
        FIRST_RUN.get_or_init(|| !path.is_file());
        let mut config = match Config::load_from(&path) {
            Ok(config) => config,
            Err(_) => {
                // Файл есть, но не читается — откладываем его, а не затираем (он общий с Python-версией)
                if path.is_file() {
                    let _ = fs::rename(&path, path.with_extension(format!("broken-{}.json", chrono::Local::now().format("%Y%m%d-%H%M%S"))));
                }
                let imported = if is_alpha_build() && !sandboxed() {
                    python_data_dir().map(|d| d.join("config.json")).filter(|p| p.is_file()).and_then(|p| Config::load_from(&p).ok())
                } else {
                    None
                };
                let config = imported.unwrap_or_default();
                let _ = config.save_to(&path);
                config
            }
        };
        if !is_alpha_build() && !sandboxed() {
            if let Some(alpha) = alpha_data_dir() {
                if config.import_alpha(&alpha, &data_dir()) {
                    let _ = config.save_to(&path);
                }
            }
        }
        config
    }

    /// Один раз забрать из папки alpha сборки, которых нет здесь (по имени и папке игры), и связи с GitHub.
    /// true — настройки изменились.
    pub fn import_alpha(&mut self, alpha_dir: &Path, own_dir: &Path) -> bool {
        if self.setting_bool(ALPHA_IMPORTED, false) {
            return false;
        }
        self.set_setting(ALPHA_IMPORTED, true);
        let Ok(alpha) = Config::load_from(&alpha_dir.join("config.json")) else { return true };
        for (name, profile) in alpha.profiles {
            let same_folder = self.profiles.values().any(|p| !p.mods_path.is_empty() && p.mods_path == profile.mods_path);
            if !self.profiles.contains_key(&name) && !same_folder && !profile.mods_path.is_empty() {
                self.profiles.insert(name, profile);
            }
        }
        let links = |dir: &Path| -> Map<String, Value> {
            fs::read(dir.join(GITHUB_LINKS)).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_default()
        };
        let mut merged = links(own_dir);
        let before = merged.len();
        for (key, value) in links(alpha_dir) {
            merged.entry(key).or_insert(value);
        }
        if merged.len() != before {
            if let Ok(raw) = serde_json::to_vec_pretty(&merged) {
                let _ = fs::write(own_dir.join(GITHUB_LINKS), raw);
            }
        }
        true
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

    /// Экспорт настроек в один файл (тот же формат, что у Python-версии): сборки, настройки, метки, заметки,
    /// избранное — без положения окна.
    pub fn export_to(&self, path: &Path) -> Result<()> {
        let mut data = serde_json::to_value(self)?;
        if let Some(map) = data.as_object_mut() {
            map.remove("window");
            map.insert("format".into(), EXPORT_FORMAT.into());
            map.insert("app_version".into(), env!("CARGO_PKG_VERSION").into());
        }
        fs::write(path, serde_json::to_vec_pretty(&data)?).with_context(|| tr!("не записывается {0}", path.display()))?;
        Ok(())
    }

    /// Читает файл экспорта настроек. Ошибка — если это не файл настроек программы.
    pub fn import_from(path: &Path) -> Result<Config> {
        let raw = fs::read(path).with_context(|| tr!("Не удалось прочитать файл: {0}", path.display()))?;
        let mut data: Value = serde_json::from_slice(&raw).map_err(|e| anyhow::anyhow!(tr!("Не удалось прочитать файл: {0}", e)))?;
        if data.get("format").and_then(Value::as_str) != Some(EXPORT_FORMAT) {
            anyhow::bail!(tr!("Это не файл настроек Minecraft Mod Updater."));
        }
        if let Some(map) = data.as_object_mut() {
            map.remove("format");
            map.remove("app_version");
            map.remove("window");
        }
        let mut config: Config = serde_json::from_value(data)?;
        config.normalize();
        Ok(config)
    }

    /// Добавляет из импортированных настроек сборки (занятые имена — с пометкой «(импорт)»), метки, заметки и
    /// избранное, ничего не удаляя.
    pub fn merge_from(&mut self, other: Config) {
        for (name, profile) in other.profiles {
            let name = if self.profiles.contains_key(&name) { tr!("{0} (импорт)", name) } else { name };
            if !self.profiles.contains_key(&name) {
                self.profiles.insert(name, profile);
            }
        }
        for (key, tags) in other.mod_tags {
            self.mod_tags.entry(key).or_insert(tags);
        }
        for (key, note) in other.mod_notes {
            self.mod_notes.entry(key).or_insert(note);
        }
        for fav in other.favorites {
            if !self.favorites.contains(&fav) {
                self.favorites.push(fav);
            }
        }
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
    fn alpha_profiles_are_imported_once() {
        let alpha = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let mut old = Config::default();
        old.profiles.clear();
        for (name, path) in [("Общая", "C:/games/a"), ("Только в alpha", "C:/games/b"), ("Та же папка", "C:/games/c")] {
            old.profiles.insert(name.into(), Profile { mods_path: path.into(), ..Profile::default() });
        }
        old.save_to(&alpha.path().join("config.json")).unwrap();
        fs::write(alpha.path().join(GITHUB_LINKS), r#"{"a.jar": "x/a", "b.jar": "x/b"}"#).unwrap();
        fs::write(own.path().join(GITHUB_LINKS), r#"{"a.jar": "mine/a"}"#).unwrap();

        let mut config = Config::default();
        config.profiles.clear();
        config.profiles.insert("Общая".into(), Profile { mods_path: "C:/games/a".into(), ..Profile::default() });
        config.profiles.insert("Другое имя".into(), Profile { mods_path: "C:/games/c".into(), ..Profile::default() });
        assert!(config.import_alpha(alpha.path(), own.path()));
        assert_eq!(config.profiles.keys().collect::<Vec<_>>(), ["Общая", "Другое имя", "Только в alpha"]);
        let links: Value = serde_json::from_slice(&fs::read(own.path().join(GITHUB_LINKS)).unwrap()).unwrap();
        assert_eq!(links, serde_json::json!({"a.jar": "mine/a", "b.jar": "x/b"}));
        // Второй раз ничего не делает, даже если сборку удалили
        config.profiles.shift_remove("Только в alpha");
        assert!(!config.import_alpha(alpha.path(), own.path()));
        assert!(!config.profiles.contains_key("Только в alpha"));
    }

    /// Настоящий config.json Python-версии читается и сохраняется без потерь:
    /// `MMU_PYTHON_CONFIG=путь cargo test -p mmu-core real_python_config -- --ignored`
    #[test]
    #[ignore]
    fn real_python_config_roundtrip() {
        let path = std::env::var("MMU_PYTHON_CONFIG").expect("MMU_PYTHON_CONFIG");
        let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let config = Config::load_from(Path::new(&path)).expect("читается");
        let saved = serde_json::to_value(&config).unwrap();
        fn lost(a: &Value, b: &Value, at: &str, out: &mut Vec<String>) {
            match (a, b) {
                (Value::Object(a), Value::Object(b)) => {
                    for (k, v) in a {
                        match b.get(k) {
                            Some(w) => lost(v, w, &format!("{at}.{k}"), out),
                            None => out.push(format!("{at}.{k}")),
                        }
                    }
                }
                _ if a != b => out.push(format!("{at}: {a} → {b}")),
                _ => {}
            }
        }
        let mut out = Vec::new();
        lost(&original, &saved, "", &mut out);
        assert!(out.is_empty(), "изменилось при сохранении:\n{}", out.join("\n"));
    }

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

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn export_import_and_merge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut config = Config::default();
        config.normalize();
        config.profiles.insert("Pack".into(), Profile { mods_path: "C:\\p".into(), ..Default::default() });
        config.mod_notes.insert("k".into(), "note".into());
        config.extra.insert("window".into(), serde_json::json!({"geometry": "x"}));
        config.export_to(&path).unwrap();
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["format"], EXPORT_FORMAT);
        assert!(raw.get("window").is_none());

        let imported = Config::import_from(&path).unwrap();
        assert_eq!(imported.profiles["Pack"].mods_path, "C:\\p");
        let mut mine = Config::default();
        mine.normalize();
        mine.profiles.insert("Pack".into(), Profile::default());
        mine.merge_from(imported);
        assert!(mine.profiles.contains_key(&tr!("{0} (импорт)", "Pack")));
        assert_eq!(mine.mod_notes["k"], "note");

        fs::write(&path, b"{\"profiles\": {}}").unwrap();
        assert!(Config::import_from(&path).is_err());
    }
}
