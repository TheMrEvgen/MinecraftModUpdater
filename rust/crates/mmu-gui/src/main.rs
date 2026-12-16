//! Окно Minecraft Mod Updater (alpha). Разметка — ui/*.slint, логика — app.rs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod catalog;
mod icons;
mod modpack_tools;
mod modpacks;
mod stats;

use std::path::PathBuf;

slint::include_modules!();

/// Что просили при запуске. После перехода с Python-версии этот .exe стоит на месте ModUpdater.exe,
/// поэтому приходят и её аргументы: --uninstall из «Установки программ», .mrpack двойным щелчком, ссылки modupdater://.
#[derive(Debug, PartialEq)]
enum Launch {
    /// Папка игры или экземпляра — открыть сборку (добавить, если её нет)
    Folder(PathBuf),
    Uninstall,
    Modpack(PathBuf),
    Link(String),
    Nothing,
}

fn parse_args(args: &[String]) -> Launch {
    if args.iter().any(|a| a == "--uninstall") {
        return Launch::Uninstall;
    }
    // Флаги Python-версии (--restarted, --quiet, --minimized…) пропускаем
    let Some(arg) = args.iter().find(|a| !a.starts_with("--")) else { return Launch::Nothing };
    if arg.starts_with("modupdater://") {
        return Launch::Link(arg.clone());
    }
    let path = PathBuf::from(arg);
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mrpack") || e.eq_ignore_ascii_case("zip")) {
        return Launch::Modpack(path);
    }
    if path.is_dir() {
        Launch::Folder(path)
    } else {
        Launch::Nothing
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    app::init(&ui);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let launch = parse_args(&args);
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || match launch {
        Launch::Folder(path) => app::open_path(&path),
        Launch::Uninstall => app::notice("Удаление программы пока не перенесено в новую версию — удалите папку программы вручную"),
        Launch::Modpack(path) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mrpack")) => app::open_modpack_file(&path),
        Launch::Modpack(path) => app::notice(&format!(
            "Сборки CurseForge (.zip) переносятся следующим этапом — пока откройте {} в Python-версии",
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        )),
        Launch::Link(_) => app::notice("Ссылки modupdater:// пока не поддерживаются в новой версии"),
        Launch::Nothing => {}
    });

    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn launch_arguments() {
        assert_eq!(parse_args(&args(&[])), Launch::Nothing);
        assert_eq!(parse_args(&args(&["--restarted"])), Launch::Nothing);
        assert_eq!(parse_args(&args(&["--uninstall", "--quiet"])), Launch::Uninstall);
        assert_eq!(parse_args(&args(&["C:\\x\\pack.mrpack"])), Launch::Modpack("C:\\x\\pack.mrpack".into()));
        assert!(matches!(parse_args(&args(&["modupdater://install/abc"])), Launch::Link(_)));
        let dir = std::env::temp_dir();
        assert_eq!(parse_args(&args(&["--restarted", dir.to_str().unwrap()])), Launch::Folder(dir.clone()));
        assert_eq!(parse_args(&args(&["C:\\нет\\такой\\папки"])), Launch::Nothing);
    }
}
