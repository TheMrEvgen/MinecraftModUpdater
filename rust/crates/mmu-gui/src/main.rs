//! Окно Minecraft Mod Updater (Rust-версия). Разметка — ui/*.slint, логика — app.rs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod background;
mod catalog;
mod gameplay;
mod icons;
mod instance;
mod links;
mod manual;
mod modpack_tools;
mod modpacks;
mod stats;
mod tools;
mod tray;
mod updates;

use std::path::PathBuf;
use std::time::Duration;

use mmu_core::installer;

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
    if arg.to_lowercase().starts_with("modupdater:") {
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let paths = installer::default_paths();
    // «Удалить» без вопросов (QuietUninstallString) — без окна
    if has("--uninstall") && has("--quiet") {
        let running_installed = installer::state(&paths).running_installed;
        installer::uninstall(&paths, false, running_installed);
        return Ok(());
    }
    let uninstall = has("--uninstall");
    if !uninstall {
        if has(instance::RESTART_FLAG) {
            instance::wait_for_previous(Duration::from_secs(20)); // Перезапуск: прежняя копия ещё закрывается
        } else {
            // Программа уже открыта: отдаём ей файл или ссылку и выходим
            let mut message = instance::external_args(&args);
            if message.is_empty() {
                message.push(if has(installer::TRAY_FLAG) { installer::TRAY_FLAG } else { "--activate" }.to_string());
            }
            if instance::send_to_running(&message) {
                return Ok(());
            }
        }
    }

    {
        let config = mmu_core::config::Config::load();
        background::apply_language(&config);
        background::apply_ui_scale(&config);
    }
    let ui = AppWindow::new()?;
    background::select_ui_language();
    app::init(&ui);
    if !uninstall {
        instance::serve(links::post_external);
        installer::mark_running_version(&paths);
    }
    let in_tray = !uninstall && has(installer::TRAY_FLAG) && parse_args(&args) == Launch::Nothing;
    app::with_app(|a| a.background_start(in_tray));
    let hidden = app::with_app(|a| a.starts_hidden()).unwrap_or(false);

    let launch = parse_args(&args);
    slint::Timer::single_shot(Duration::from_millis(50), move || match launch {
        Launch::Folder(path) => app::open_path(&path),
        Launch::Uninstall => links::uninstall_flow(),
        Launch::Modpack(path) => app::open_modpack_file(&path),
        Launch::Link(link) => links::open_link(&link),
        Launch::Nothing => {}
    });

    // Окно можно спрятать в трей, поэтому цикл событий идёт до явного выхода, а не до закрытия окна
    if !hidden {
        ui.show()?;
    }
    let result = slint::run_event_loop_until_quit();
    let _ = ui.hide();
    app::with_app(|a| a.background_stop());
    instance::stop();
    result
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
