//! Ядро Minecraft Mod Updater: всё, что не зависит от интерфейса.
//!
//! Соответствие модулям Python-версии (main):
//! - [`jar`] — `scanner.read_mod_metadata`, `content.enabled_name`
//! - [`hash`] — `mod_updater_logic.get_file_hash`, `verify_file_hashes`
//! - [`modrinth`] — запросы к Modrinth из `mod_updater_logic`
//! - [`curseforge`] — `curseforge.py` (второй источник модов, отпечатки файлов)
//! - [`scan`] — `scanner.scan_mods` (Modrinth, CurseForge и GitHub, зависимости)
//! - [`github`] — `github_source.py` (выпуски GitHub как третий источник)
//! - [`snapshots`] — снимки сборки из `updater.py`, [`crash`] — `crash_analysis.py`,
//!   [`bisect`] — `bisect_session.py`, [`game`] — наблюдение из `game_runner.py` и `launch_history.py`
//! - [`self_update`] — `self_update.py` для выпусков `rust-v*`
//! - [`installer`] — `installer.py` (ярлыки, «Установка программ», .mrpack и ссылки `modupdater://`, удаление)
//! - [`cache`] — `ModCache` (кэш сканирования в `mod_cache.db`)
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
//! - [`launchers`] — `launchers.py` (сборки во всех лаунчерах), [`official`] — `official_launcher.py`,
//!   [`modrinth_app`] — `modrinth_app.py`, [`transfer`] — `modpack_targets.py` и перенос из `maintenance.py`
//! - [`exporters`] — `exporters.py` (строка «Поделиться», .mrpack, архив CurseForge),
//!   [`server`] — `server_pack.py` и `modpack_server.py`
//! - [`java`] — часть `java_check.py`, [`loaders`] — версии загрузчиков, [`process`] — процессы и Корзина

#[macro_use]
pub mod i18n;
pub mod all_packs;
pub mod background;
pub mod bisect;
pub mod cache;
pub mod catalog;
pub mod compat;
pub mod config;
pub mod console;
pub mod content;
pub mod crash;
pub mod curseforge;
pub mod detect;
pub mod downloads;
pub mod exporters;
pub mod game;
pub mod github;
pub mod hash;
pub mod install;
pub mod installer;
pub mod jar;
pub mod java;
pub mod launch;
pub mod launch_settings;
pub mod launcher;
pub mod loader_check;
pub mod launchers;
pub mod loaders;
pub mod maintenance;
pub mod malware;
pub mod migrate;
pub mod model;
pub mod modpack;
pub mod modpack_maint;
pub mod modpack_manual;
pub mod modrinth;
pub mod modrinth_app;
pub mod official;
pub mod ops;
pub mod process;
pub mod scan;
pub mod self_update;
pub mod server;
pub mod shortcuts;
pub mod snapshots;
pub mod stats;
pub mod transaction;
pub mod transfer;
pub mod unused;
pub mod view;

pub use content::Content;
pub use model::{Channel, Loader, ModEntry, Status};

/// Версия программы (общая для ядра, консольной версии и окон).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
