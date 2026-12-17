//! Запуск сборки (перенос части `game_runner.py`): Prism и MultiMC запускают экземпляр сразу,
//! остальные лаунчеры просто открываются.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Result};

use crate::config::Profile;

fn env_dir(name: &str, default: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(default))
}

fn first_file(paths: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    paths.into_iter().find(|p| p.is_file())
}

/// Папка экземпляра Prism по папке игры (`…/instances/<сборка>/minecraft`).
pub fn instance_dir(game_dir: &Path) -> PathBuf {
    let name = game_dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name == "minecraft" || name == ".minecraft" {
        game_dir.parent().unwrap_or(game_dir).to_path_buf()
    } else {
        game_dir.to_path_buf()
    }
}

pub fn find_prism_exe(data_root: &Path) -> Option<PathBuf> {
    let local = env_dir("LOCALAPPDATA", "");
    let programs = env_dir("ProgramFiles", r"C:\Program Files");
    let home = env_dir("USERPROFILE", "");
    first_file([
        data_root.join("prismlauncher.exe"), // Портативная версия
        local.join("Programs").join("PrismLauncher").join("prismlauncher.exe"),
        programs.join("PrismLauncher").join("prismlauncher.exe"),
        home.join("scoop").join("apps").join("prismlauncher").join("current").join("prismlauncher.exe"),
    ])
}

pub fn find_launcher_exe(source: &str) -> Option<PathBuf> {
    let local = env_dir("LOCALAPPDATA", "");
    let programs = env_dir("ProgramFiles", r"C:\Program Files");
    let programs86 = env_dir("ProgramFiles(x86)", r"C:\Program Files (x86)");
    match source {
        "modrinth" => first_file([
            local.join("Programs").join("Modrinth App").join("Modrinth App.exe"),
            local.join("Modrinth App").join("Modrinth App.exe"),
            programs.join("Modrinth App").join("Modrinth App.exe"),
        ]),
        "curseforge" => first_file([
            local.join("Programs").join("CurseForge Windows").join("CurseForge.exe"),
            local.join("Programs").join("CurseForge").join("CurseForge.exe"),
        ]),
        "official" => first_file([
            programs86.join("Minecraft Launcher").join("MinecraftLauncher.exe"),
            programs.join("Minecraft Launcher").join("MinecraftLauncher.exe"),
        ]),
        _ => None,
    }
}

/// Запускает сборку. Ошибка — если лаунчер не найден.
pub fn launch(profile: &Profile) -> Result<String> {
    let game_dir = profile.game_dir();
    match profile.source.as_str() {
        "prism" | "multimc" => {
            let inst = instance_dir(&game_dir);
            let data_root = inst.parent().and_then(Path::parent).unwrap_or(&inst).to_path_buf();
            let exe = if profile.source == "prism" {
                find_prism_exe(&data_root)
            } else {
                first_file([data_root.join("MultiMC.exe")])
            };
            let Some(exe) = exe else { bail!(tr!("Не найден {0}", profile.source_title())) };
            let flag = if profile.source == "prism" { "--launch" } else { "-l" };
            let id = inst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Command::new(&exe).arg(flag).arg(&id).spawn()?;
            Ok(tr!("Запускается «{0}» в {1}", id, profile.source_title()))
        }
        source => {
            if let Some(id) = profile.extra.get("launcher_id").and_then(|v| v.as_str()).filter(|_| source == "official") {
                // Лаунчер откроется сразу с установкой этой сборки
                crate::official::mark_last_used(&crate::official::minecraft_dir(), id);
            }
            let Some(exe) = find_launcher_exe(source) else {
                bail!(tr!("Не найден лаунчер этой сборки — запустите игру из своего лаунчера"));
            };
            Command::new(&exe).spawn()?;
            Ok(tr!("Открыт {0} — запустите сборку в нём", profile.source_title()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_folder() {
        let inst = Path::new("C:/P/instances/Pack");
        assert_eq!(instance_dir(&inst.join("minecraft")), inst);
        assert_eq!(instance_dir(&inst.join(".minecraft")), inst);
        assert_eq!(instance_dir(inst), inst);
    }
}
