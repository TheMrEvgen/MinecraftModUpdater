//! Java на компьютере и память игры (перенос части `java_check.py`): какая Java нужна версии игры,
//! где она лежит (лаунчеры держат свою), сколько памяти дать сборке.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::process::no_window;

const MAX_RECOMMENDED_GB: u64 = 10;
/// Столько оставляем Windows и остальным программам
const SYSTEM_RESERVE_GB: u64 = 3;

fn game_parts(game_version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = game_version.trim().split(['.', '-', ' ']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// (наименьшая, наибольшая) версия Java для версии игры. None — версия неизвестна (снапшот).
pub fn required_java(game_version: &str, loader: Option<&str>) -> Option<(u32, Option<u32>)> {
    let (major, minor, patch) = game_parts(game_version)?;
    if major >= 26 {
        return Some((25, None)); // Новая нумерация Minecraft (26.1 и дальше)
    }
    if major != 1 {
        return None;
    }
    Some(if minor >= 21 || (minor == 20 && patch >= 5) {
        (21, None)
    } else if minor >= 18 {
        (17, None)
    } else if minor == 17 {
        (16, None)
    } else {
        // Старый Forge (LaunchWrapper) на Java 9+ не запускается
        (8, (loader == Some("forge") && minor <= 12).then_some(8))
    })
}

/// «21.0.7» → 21, «1.8.0_392» → 8.
pub fn java_major(version: &str) -> Option<u32> {
    let mut parts = version.trim().split(['.', '_', '-', '+']);
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 {
        parts.next().and_then(|p| p.parse().ok()).or(Some(0))
    } else {
        Some(first)
    }
}

/// Версия Java по исполняемому файлу (`java -version`). javaw.exe ничего не пишет — берём java.exe рядом.
pub fn java_version_of(path: &Path) -> Option<u32> {
    let mut path = if path.is_dir() { path.join("bin").join("java.exe") } else { path.to_path_buf() };
    if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("javaw.exe")) {
        path.set_file_name("java.exe");
    }
    let mut command = Command::new(&path);
    command.arg("-version");
    no_window(&mut command);
    let output = command.output().ok()?;
    let text = format!("{}{}", String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout));
    let start = text.find("version \"")? + 9;
    let end = text[start..].find('"')? + start;
    java_major(&text[start..end])
}

/// Подпапки `root`, отсортированные по имени от новых к старым.
fn subdirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs.reverse();
    dirs
}

/// Папки по шаблону: `*` — любая подпапка на этом уровне.
fn expand(root: &Path, pattern: &[&str]) -> Vec<PathBuf> {
    let mut current = vec![root.to_path_buf()];
    for part in pattern {
        current = current
            .iter()
            .flat_map(|dir| if *part == "*" { subdirs(dir) } else { vec![dir.join(part)] })
            .collect();
    }
    current
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// java.exe на компьютере: JAVA_HOME, PATH, своя Java лаунчеров и обычные папки JDK.
pub fn java_candidates() -> Vec<PathBuf> {
    let exe = "java.exe";
    let mut found = Vec::new();
    if let Some(home) = env_path("JAVA_HOME") {
        found.push(home.join("bin").join(exe));
    }
    if let Some(path) = std::env::var_os("PATH") {
        found.extend(std::env::split_paths(&path).map(|dir| dir.join(exe)));
    }
    let appdata = env_path("APPDATA").unwrap_or_default();
    let local = env_path("LOCALAPPDATA").unwrap_or_default();
    let mut patterns: Vec<(PathBuf, Vec<&str>)> = vec![
        // Minecraft Launcher качает свою Java (обычный и из Microsoft Store)
        (appdata.join(".minecraft").join("runtime"), vec!["*", "*", "*", "bin"]),
        (
            local.join("Packages").join("Microsoft.4297127D64EC6_8wekyb3d8bbwe").join("LocalCache").join("Local").join("runtime"),
            vec!["*", "*", "*", "bin"],
        ),
        (appdata.join("PrismLauncher").join("java"), vec!["*", "bin"]),
        (appdata.join("PrismLauncher").join("java"), vec!["*", "*", "bin"]),
        (appdata.join("ModrinthApp").join("meta").join("java_versions"), vec!["*", "bin"]),
    ];
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = env_path(key) {
            for vendor in ["Java", "Eclipse Adoptium", "Microsoft", "Zulu", "BellSoft", "Amazon Corretto", "Semeru"] {
                patterns.push((root.join(vendor), vec!["*", "bin"]));
            }
        }
    }
    for (root, pattern) in patterns {
        found.extend(expand(&root, &pattern).into_iter().map(|dir| dir.join(exe)));
    }
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|p| p.is_file() && seen.insert(p.to_string_lossy().to_lowercase()))
        .collect()
}

/// Подходящая Java (версия от `minimum` до `maximum`). None — на компьютере такой нет.
pub fn find_java(minimum: u32, maximum: Option<u32>) -> Option<PathBuf> {
    java_candidates().into_iter().find(|path| {
        java_version_of(path).is_some_and(|v| v >= minimum && maximum.is_none_or(|max| v <= max))
    })
}

/// Объём оперативной памяти компьютера, МБ. None — неизвестно.
#[cfg(windows)]
pub fn total_memory_mb() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: структура того размера и вида, что ждёт GlobalMemoryStatusEx; длина записана в первое поле.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    (ok != 0).then_some(status.total_phys / (1024 * 1024))
}

#[cfg(not(windows))]
pub fn total_memory_mb() -> Option<u64> {
    None
}

/// Сколько памяти выделить игре, МБ: 2 ГБ + 1 ГБ на каждые 50 модов, но не больше, чем позволяет компьютер.
pub fn recommended_memory(mod_count: usize, total_mb: Option<u64>) -> u64 {
    let mut gb = MAX_RECOMMENDED_GB.min(2 + (mod_count as u64).div_ceil(50));
    if let Some(total) = total_mb {
        gb = gb.min((total / 1024).saturating_sub(SYSTEM_RESERVE_GB)).max(2);
    }
    gb * 1024
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_for_game() {
        assert_eq!(required_java("26.4", None), Some((25, None)));
        assert_eq!(required_java("1.21.1", None), Some((21, None)));
        assert_eq!(required_java("1.20.5", None), Some((21, None)));
        assert_eq!(required_java("1.20.4", None), Some((17, None)));
        assert_eq!(required_java("1.17.1", None), Some((16, None)));
        assert_eq!(required_java("1.12.2", Some("forge")), Some((8, Some(8))));
        assert_eq!(required_java("1.16.5", Some("forge")), Some((8, None)));
        assert_eq!(required_java("24w14a", None), None);
        assert_eq!(java_major("1.8.0_392"), Some(8));
        assert_eq!(java_major("21.0.7"), Some(21));
    }

    #[test]
    fn memory() {
        assert_eq!(recommended_memory(0, None), 2048);
        assert_eq!(recommended_memory(120, None), 5 * 1024);
        assert_eq!(recommended_memory(1000, None), 10 * 1024);
        assert_eq!(recommended_memory(300, Some(8 * 1024)), 5 * 1024);
        assert_eq!(recommended_memory(300, Some(4 * 1024)), 2 * 1024);
    }
}
