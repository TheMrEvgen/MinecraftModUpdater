//! Окно Minecraft Mod Updater (Rust-версия). Разметка — ui/*.slint, логика — app.rs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod background;
mod catalog;
mod gameplay;
mod icons;
mod instance;
mod launch_check;
mod all_packs;
mod downloads;
mod maintenance;
mod palette;
mod onboarding;
mod migrate;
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

/// Окно собрано без консоли: для консольного режима подключаемся к консоли того, кто запустил
/// (cmd, PowerShell); вывод, перенаправленный в файл (планировщик), так и идёт в файл.
#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(process: u32) -> i32;
        fn GetStdHandle(which: u32) -> isize;
        fn SetStdHandle(which: u32, handle: isize) -> i32;
        fn CreateFileW(name: *const u16, access: u32, share: u32, security: *const u8, disposition: u32, flags: u32, template: isize) -> isize;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const GENERIC_READ_WRITE: u32 = 0x8000_0000 | 0x4000_0000;
    const SHARE_READ_WRITE: u32 = 1 | 2;
    const OPEN_EXISTING: u32 = 3;
    // SAFETY: обычные вызовы WinAPI; строка CONOUT$ завершена нулём и живёт до конца вызова.
    unsafe {
        let valid = |h: isize| h != 0 && h != -1;
        if valid(GetStdHandle(STD_OUTPUT_HANDLE)) {
            return; // Вывод уже перенаправлен (в файл или канал)
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        let name: Vec<u16> = "CONOUT$".encode_utf16().chain(Some(0)).collect();
        let console = CreateFileW(name.as_ptr(), GENERIC_READ_WRITE, SHARE_READ_WRITE, std::ptr::null(), OPEN_EXISTING, 0, 0);
        if valid(console) {
            SetStdHandle(STD_OUTPUT_HANDLE, console);
            SetStdHandle(STD_ERROR_HANDLE, console);
        }
    }
}

#[cfg(not(windows))]
fn attach_console() {}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    // Консольный режим Python-версии: ModUpdater.exe --profile Server --update-all (планировщик, серверы)
    if mmu_core::console::wants_console(&args) || has("--help") || has("-h") {
        attach_console();
        background::apply_language(&mmu_core::config::Config::load());
        let mut out = std::io::stdout();
        let code = mmu_core::console::run(&args, &mut out);
        println!();
        std::process::exit(code.into());
    }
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
