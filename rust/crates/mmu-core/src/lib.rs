//! Ядро Minecraft Mod Updater: всё, что не зависит от интерфейса.
//!
//! Соответствие модулям Python-версии (main):
//! - [`jar`] — `scanner.read_mod_metadata`, `content.enabled_name`
//! - [`hash`] — `mod_updater_logic.get_file_hash`, `verify_file_hashes`
//! - [`modrinth`] — запросы к Modrinth из `mod_updater_logic`
//! - [`curseforge`] — `curseforge.py` (второй источник модов, отпечатки файлов)
//! - [`scan`] — `scanner.scan_mods` (пока без зависимостей, CurseForge и GitHub)
//! - [`transaction`] — `updater.UpdateTransaction` и откат; формат бэкапов тот же,
//!   поэтому Python-версия видит и откатывает изменения, сделанные Rust-версией, и наоборот
//! - [`install`] — `updater.install_mod`, `mod_updater_logic.download_file`
//! - [`detect`] — `game_detection` (версия игры и загрузчик по папке)
//! - [`config`] — `config.py` (настройки и сборки, тот же формат)
//! - [`content`] — `content.py` (моды, шейдеры, ресурспаки, датапаки)
//! - [`ops`] — выключение, удаление, иконки
//! - [`view`] — `view_model.py` (группы, фильтры, метки, поиск, сортировка)
//! - [`modpack`], [`modpack_maint`], [`modpack_manual`] — установка, проверка и обновление готовых сборок
//!   (Modrinth .mrpack и CurseForge .zip), файлы «только с сайта»
//! - [`stats`] — `stats.py`, `launch_history.stats` (страница «Статистика»)

pub mod catalog;
pub mod config;
pub mod content;
pub mod curseforge;
pub mod detect;
pub mod hash;
pub mod install;
pub mod jar;
pub mod launch;
pub mod model;
pub mod modpack;
pub mod modpack_maint;
pub mod modpack_manual;
pub mod modrinth;
pub mod ops;
pub mod scan;
pub mod stats;
pub mod transaction;
pub mod view;

pub use content::Content;
pub use model::{Channel, Loader, ModEntry, Status};

/// Версия программы (общая для ядра, консольной версии и окон).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
