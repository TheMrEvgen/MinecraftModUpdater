//! Окно Minecraft Mod Updater (alpha). Разметка — ui/*.slint, логика — app.rs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod catalog;
mod icons;
mod stats;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    app::init(&ui);

    // ModUpdater-alpha.exe <папка> — открыть эту сборку (добавить, если её нет в списке)
    if let Some(arg) = std::env::args_os().nth(1) {
        let path = std::path::PathBuf::from(arg);
        slint::Timer::single_shot(std::time::Duration::from_millis(50), move || app::open_path(&path));
    }

    ui.run()
}
