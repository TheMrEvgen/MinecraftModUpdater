//! Типы контента сборки: моды, шейдеры, ресурспаки и датапаки (перенос `content.py`).

use std::fs;
use std::path::{Path, PathBuf};

use crate::jar::enabled_name;
use crate::model::Loader;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Content {
    #[default]
    Mods,
    Shaders,
    ResourcePacks,
    DataPacks,
}

impl Content {
    pub const ALL: [Content; 4] = [Content::Mods, Content::Shaders, Content::ResourcePacks, Content::DataPacks];

    pub fn key(self) -> &'static str {
        match self {
            Content::Mods => "mods",
            Content::Shaders => "shaders",
            Content::ResourcePacks => "resourcepacks",
            Content::DataPacks => "datapacks",
        }
    }

    pub fn from_key(key: &str) -> Content {
        Content::ALL.into_iter().find(|c| c.key() == key).unwrap_or_default()
    }

    pub fn title(self) -> &'static str {
        match self {
            Content::Mods => tr!("Моды"),
            Content::Shaders => tr!("Шейдеры"),
            Content::ResourcePacks => tr!("Ресурспаки"),
            Content::DataPacks => tr!("Датапаки"),
        }
    }

    /// Имя папки внутри папки игры (у датапаков — внутри мира).
    pub fn folder(self) -> &'static str {
        match self {
            Content::Mods => "mods",
            Content::Shaders => "shaderpacks",
            Content::ResourcePacks => "resourcepacks",
            Content::DataPacks => "datapacks",
        }
    }

    pub fn has_dependencies(self) -> bool {
        self == Content::Mods
    }

    pub fn per_world(self) -> bool {
        self == Content::DataPacks
    }

    pub fn project_type(self) -> &'static str {
        match self {
            Content::Mods => "mod",
            Content::Shaders => "shader",
            Content::ResourcePacks => "resourcepack",
            Content::DataPacks => "datapack",
        }
    }

    /// Значения `loaders` для запросов к Modrinth.
    pub fn loaders(self, loader: Loader) -> Vec<&'static str> {
        match self {
            Content::Mods => vec![loader.as_str()],
            Content::Shaders => vec!["iris", "optifine", "canvas", "vanilla"],
            Content::ResourcePacks => vec!["minecraft"],
            Content::DataPacks => vec!["datapack"],
        }
    }

    pub fn matches(self, file_name: &str) -> bool {
        let name = enabled_name(file_name).to_ascii_lowercase();
        match self {
            Content::Mods => name.ends_with(".jar"),
            _ => name.ends_with(".zip"),
        }
    }

    /// Папка этого типа контента. Для датапаков нужен мир.
    pub fn path(self, game_dir: &Path, world: Option<&str>) -> Option<PathBuf> {
        if self.per_world() {
            world.map(|w| game_dir.join("saves").join(w).join(self.folder()))
        } else {
            Some(game_dir.join(self.folder()))
        }
    }
}

/// Миры в saves (папки с level.dat), последние сыгранные — первыми.
pub fn list_worlds(game_dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(game_dir.join("saves")) else { return Vec::new() };
    let mut worlds: Vec<(std::time::SystemTime, String)> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let modified = fs::metadata(e.path().join("level.dat")).and_then(|m| m.modified()).ok()?;
            Some((modified, e.file_name().to_string_lossy().into_owned()))
        })
        .collect();
    worlds.sort_by(|a, b| b.cmp(a));
    worlds.into_iter().map(|(_, name)| name).collect()
}

/// Выбранный мир, если он ещё есть, иначе последний сыгранный.
pub fn pick_world(game_dir: &Path, wanted: Option<&str>) -> Option<String> {
    let worlds = list_worlds(game_dir);
    match wanted {
        Some(w) if worlds.iter().any(|x| x == w) => Some(w.to_string()),
        _ => worlds.into_iter().next(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_and_paths() {
        assert!(Content::Mods.matches("a.jar.disabled"));
        assert!(!Content::Mods.matches("a.zip"));
        assert!(Content::Shaders.matches("Complementary.zip"));
        let game = Path::new("C:/g");
        assert_eq!(Content::Shaders.path(game, None).unwrap(), game.join("shaderpacks"));
        assert!(Content::DataPacks.path(game, None).is_none());
        assert_eq!(Content::DataPacks.path(game, Some("W")).unwrap(), game.join("saves").join("W").join("datapacks"));
        assert_eq!(Content::from_key("resourcepacks"), Content::ResourcePacks);
    }
}
