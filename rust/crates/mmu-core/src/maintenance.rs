//! Обслуживание сборки (как `maintenance` и `game_options` Python-версии): проверка целостности, место под
//! бэкапы и их очистка, клонирование и сравнение сборок, наборы модов, перенос настроек игры (options.txt).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};

use crate::content::Content;
use crate::jar::enabled_name;
use crate::model::ModEntry;
use crate::{snapshots, transaction};

// ------------------------------------------------------------------ Проверка целостности

const PARTIAL_SUFFIXES: [&str; 2] = [".part", ".tmp"];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Integrity {
    /// Не открываются как архив — игра на них упадёт
    pub broken: Vec<PathBuf>,
    /// Остатки прерванной загрузки (*.part, *.tmp)
    pub partial: Vec<PathBuf>,
    /// Файлы нулевого размера
    pub empty: Vec<PathBuf>,
}

impl Integrity {
    pub fn all(&self) -> Vec<PathBuf> {
        self.broken.iter().chain(&self.empty).chain(&self.partial).cloned().collect()
    }

    pub fn is_clean(&self) -> bool {
        self.broken.is_empty() && self.partial.is_empty() && self.empty.is_empty()
    }
}

fn opens_as_zip(path: &Path) -> bool {
    fs::File::open(path).ok().and_then(|f| zip::ZipArchive::new(std::io::BufReader::new(f)).ok()).is_some_and(|z| !z.is_empty())
}

/// Битые, пустые и недокачанные файлы папки.
pub fn check_integrity(folder: &Path, content: Content) -> Integrity {
    let mut result = Integrity::default();
    let Ok(dir) = fs::read_dir(folder) else { return result };
    let mut paths: Vec<PathBuf> = dir.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if PARTIAL_SUFFIXES.iter().any(|s| name.ends_with(s)) {
            result.partial.push(path);
        } else if content.matches(&name) {
            if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) == 0 {
                result.empty.push(path);
            } else if !opens_as_zip(&path) {
                result.broken.push(path);
            }
        }
    }
    result
}

// ------------------------------------------------------------------ Бэкапы: занятое место и очистка

/// Номер файла на диске: жёсткие ссылки на один файл дают одинаковый номер.
#[cfg(windows)]
pub(crate) fn file_id(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let file = fs::File::open(path).ok()?;
    // SAFETY: структура заполняется функцией; дескриптор открытого файла действителен, пока жив `file`.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    (ok != 0).then_some((info.dwVolumeSerialNumber, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64))
}

#[cfg(unix)]
pub(crate) fn file_id(path: &Path) -> Option<(u32, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev() as u32, meta.ino()))
}

fn live_ids(folder: &Path) -> HashSet<(u32, u64)> {
    fs::read_dir(folder).map(|d| d.flatten().filter_map(|e| file_id(&e.path())).collect()).unwrap_or_default()
}

/// Размер папки без файлов, которые на самом деле общие (жёсткие ссылки на живые моды или друг на друга).
fn dir_size(path: &Path, skip: &HashSet<(u32, u64)>, seen: &mut HashSet<(u32, u64)>) -> u64 {
    let Ok(dir) = fs::read_dir(path) else { return 0 };
    let mut total = 0;
    for entry in dir.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size(&p, skip, seen);
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        match file_id(&p) {
            Some(id) if skip.contains(&id) || !seen.insert(id) => {}
            _ => total += size,
        }
    }
    total
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackupUsage {
    pub transactions: u64,
    pub snapshots: u64,
}

impl BackupUsage {
    pub fn total(&self) -> u64 {
        self.transactions + self.snapshots
    }
}

/// Сколько места реально занимают бэкапы папки: операции и снимки.
pub fn backups_usage(folder: &Path) -> BackupUsage {
    let live = live_ids(folder);
    let mut seen = HashSet::new();
    BackupUsage {
        transactions: dir_size(&transaction::transactions_root(folder), &live, &mut seen),
        snapshots: dir_size(&snapshots::snapshots_root(folder), &live, &mut seen),
    }
}

fn transaction_dirs(folder: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(transaction::transactions_root(folder))
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs.reverse(); // Новые первыми (имена — дата и время)
    dirs
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Удаляет старые бэкапы операций и автоматические снимки по возрасту и общему размеру. Последняя операция,
/// последний автоматический снимок и снимки, созданные вручную, не удаляются. Возвращает число удалённых папок.
pub fn prune_backups(folder: &Path, max_age_days: Option<u64>, max_bytes: Option<u64>, keep_latest: usize) -> usize {
    let auto_snapshots =
        || snapshots::list(folder).into_iter().filter(|s| s.reason != "manual").skip(1).map(|s| s.dir).collect::<Vec<_>>();
    let mut removed = 0;
    if let Some(days) = max_age_days.filter(|d| *d > 0) {
        let threshold = SystemTime::now() - Duration::from_secs(days * 86400);
        for path in transaction_dirs(folder).into_iter().skip(keep_latest).chain(auto_snapshots()) {
            if modified(&path) < threshold && fs::remove_dir_all(&path).is_ok() {
                removed += 1;
            }
        }
    }
    if let Some(limit) = max_bytes.filter(|b| *b > 0) {
        // Сначала самые старые: операции и снимки вперемешку по дате
        let mut candidates: Vec<PathBuf> = transaction_dirs(folder).into_iter().skip(keep_latest).chain(auto_snapshots()).collect();
        candidates.sort_by_key(|p| modified(p));
        let mut candidates = candidates.into_iter();
        while backups_usage(folder).total() > limit {
            let Some(path) = candidates.next() else { break };
            if fs::remove_dir_all(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

// ------------------------------------------------------------------ Клонирование сборки

const CLONE_ITEMS: [&str; 6] = ["mods", "config", "shaderpacks", "resourcepacks", "options.txt", "servers.dat"];

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == transaction::BACKUP_DIR_NAME || name.ends_with(".part") {
            continue;
        }
        let (src, dst) = (entry.path(), to.join(&name));
        if src.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            fs::copy(&src, &dst).map_err(|e| anyhow::anyhow!(tr!("не копируется {0}: {1}", src.display(), e)))?;
        }
    }
    Ok(())
}

/// Копирует моды, настройки, шейдеры и ресурспаки (и, по желанию, миры) в новую папку игры. Возвращает скопированное.
pub fn clone_game_dir(source: &Path, target: &Path, include_saves: bool) -> Result<Vec<String>> {
    if !source.is_dir() {
        bail!(tr!("Папки сборки нет: {0}", source.display()));
    }
    fs::create_dir_all(target)?;
    let mut copied = Vec::new();
    for item in CLONE_ITEMS.iter().copied().chain(include_saves.then_some("saves")) {
        let (src, dst) = (source.join(item), target.join(item));
        if src.is_dir() {
            copy_tree(&src, &dst)?;
            copied.push(item.to_string());
        } else if src.is_file() {
            fs::copy(&src, &dst)?;
            copied.push(item.to_string());
        }
    }
    Ok(copied)
}

// ------------------------------------------------------------------ Сравнение сборок

#[derive(Debug, Default, Clone)]
pub struct Comparison {
    pub only_left: Vec<ModEntry>,
    pub only_right: Vec<ModEntry>,
    /// (мод слева, мод справа) с разными версиями
    pub different: Vec<(ModEntry, ModEntry)>,
    pub same: usize,
}

fn file_key(e: &ModEntry) -> String {
    enabled_name(&e.file_name).to_lowercase()
}

/// Моды только в одной из сборок и моды с разными версиями.
pub fn compare(left: &[ModEntry], right: &[ModEntry]) -> Comparison {
    let has_file = |e: &&ModEntry| e.has_file();
    // Мод бывает опознан только с одной стороны (одну сборку проверяли через интернет, другую лишь прочитали
    // с диска) — такой мод сопоставляем по имени файла.
    let ids_by_file: HashMap<String, String> = left
        .iter()
        .chain(right)
        .filter(has_file)
        .filter_map(|e| e.project_id.clone().map(|id| (file_key(e), id)))
        .collect();
    let key = |e: &ModEntry| e.project_id.clone().or_else(|| ids_by_file.get(&file_key(e)).cloned()).unwrap_or_else(|| file_key(e));
    let a: HashMap<String, &ModEntry> = left.iter().filter(has_file).map(|e| (key(e), e)).collect();
    let b: HashMap<String, &ModEntry> = right.iter().filter(has_file).map(|e| (key(e), e)).collect();
    let version = |e: &ModEntry| {
        let v = e.current_version();
        if v.is_empty() { e.file_name.clone() } else { v.to_string() }
    };
    let name = |e: &ModEntry| e.name.to_lowercase();
    let mut result = Comparison::default();
    for (k, e) in &a {
        match b.get(k) {
            None => result.only_left.push((*e).clone()),
            Some(other) if version(e) != version(other) => result.different.push(((*e).clone(), (*other).clone())),
            Some(_) => result.same += 1,
        }
    }
    result.only_right = b.iter().filter(|(k, _)| !a.contains_key(*k)).map(|(_, e)| (*e).clone()).collect();
    result.only_left.sort_by_key(name);
    result.only_right.sort_by_key(name);
    result.different.sort_by_key(|(l, _)| name(l));
    result
}

// ------------------------------------------------------------------ Наборы модов

/// Проект (переживает обновление мода) или имя файла для модов без проекта.
pub fn preset_key(e: &ModEntry) -> String {
    e.project_id.clone().unwrap_or_else(|| file_key(e))
}

/// Ключи включённых модов — содержимое набора.
pub fn enabled_keys(entries: &[ModEntry]) -> Vec<String> {
    let mut keys: Vec<String> = entries.iter().filter(|e| e.has_file() && !e.disabled).map(preset_key).collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Что включить и что выключить, чтобы включёнными остались ровно моды набора: (включить, выключить).
pub fn preset_plan<'a>(entries: &'a [ModEntry], keys: &[String]) -> (Vec<&'a ModEntry>, Vec<&'a ModEntry>) {
    let wanted: HashSet<&String> = keys.iter().collect();
    let mut enable = Vec::new();
    let mut disable = Vec::new();
    for e in entries.iter().filter(|e| e.has_file()) {
        let should = wanted.contains(&preset_key(e));
        if should && e.disabled {
            enable.push(e);
        } else if !should && !e.disabled {
            disable.push(e);
        }
    }
    (enable, disable)
}

// ------------------------------------------------------------------ Перенос настроек игры (options.txt)

pub const OPTIONS_FILE: &str = "options.txt";
const OPTIONS_BACKUP_SUFFIX: &str = ".modupdater.bak";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OptionsCategory {
    Controls,
    Graphics,
    Sound,
    Other,
}

impl OptionsCategory {
    pub const ALL: [OptionsCategory; 4] = [Self::Controls, Self::Graphics, Self::Sound, Self::Other];

    pub fn title(self) -> &'static str {
        match self {
            Self::Controls => tr!("Управление (клавиши, мышь)"),
            Self::Graphics => tr!("Графика и экран"),
            Self::Sound => tr!("Звук"),
            Self::Other => tr!("Остальное (язык, чат, доступность…)"),
        }
    }
}

/// Своё у каждой сборки: версия формата файла и списки ресурспаков
const NEVER: [&str; 3] = ["version", "resourcePacks", "incompatibleResourcePacks"];
const CONTROL_KEYS: [&str; 10] = [
    "mouseSensitivity", "invertYMouse", "autoJump", "toggleCrouch", "toggleSprint", "rawMouseInput",
    "discrete_mouse_scroll", "mouseWheelSensitivity", "touchscreen", "operatorItemsTab",
];
const GRAPHICS_KEYS: &[&str] = &[
    "renderDistance", "simulationDistance", "graphicsMode", "guiScale", "maxFps", "fov", "enableVsync", "gamma",
    "ao", "entityShadows", "particles", "mipmapLevels", "biomeBlendRadius", "renderClouds", "cloudRange",
    "fullscreen", "fullscreenResolution", "entityDistanceScaling", "fovEffectScale", "screenEffectScale",
    "darknessEffectScale", "prioritizeChunkUpdates", "menuBackgroundBlurriness", "textureFiltering", "bobView",
    "glintSpeed", "glintStrength", "damageTiltStrength", "attackIndicator", "showAutosaveIndicator",
    "inactivityFpsLimit", "maxAnisotropyBit", "chunkSectionFadeInTime", "improvedTransparency", "vignette",
];

pub fn options_category(key: &str) -> Option<OptionsCategory> {
    if NEVER.contains(&key) {
        None
    } else if key.starts_with("key_") || CONTROL_KEYS.contains(&key) {
        Some(OptionsCategory::Controls)
    } else if key.starts_with("soundCategory_") || ["soundDevice", "showSubtitles", "directionalAudio"].contains(&key) {
        Some(OptionsCategory::Sound)
    } else if GRAPHICS_KEYS.contains(&key) {
        Some(OptionsCategory::Graphics)
    } else {
        Some(OptionsCategory::Other)
    }
}

/// Строки options.txt как (ключ, значение) — в исходном порядке. Нет файла — пусто.
pub fn read_options(path: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = fs::read(path) else { return Vec::new() };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

/// Сколько настроек каждого раздела есть в сборке (для окна выбора).
pub fn options_available(game_dir: &Path) -> HashMap<OptionsCategory, usize> {
    let mut counts = HashMap::new();
    for (key, _) in read_options(&game_dir.join(OPTIONS_FILE)) {
        if let Some(category) = options_category(&key) {
            *counts.entry(category).or_insert(0) += 1;
        }
    }
    counts
}

/// Переносит выбранные разделы настроек из одной сборки в другую. Остальные строки получателя остаются как были.
/// Возвращает (сколько строк изменено или добавлено, копия прежнего options.txt для отмены; None — файла не было).
pub fn transfer_options(source_dir: &Path, target_dir: &Path, categories: &[OptionsCategory]) -> Result<(usize, Option<PathBuf>)> {
    let source_all = read_options(&source_dir.join(OPTIONS_FILE));
    let source: Vec<(String, String)> =
        source_all.iter().filter(|(k, _)| options_category(k).is_some_and(|c| categories.contains(&c))).cloned().collect();
    if source.is_empty() {
        bail!(tr!("В сборке-источнике нет таких настроек — запустите её хотя бы раз."));
    }
    let target_path = target_dir.join(OPTIONS_FILE);
    let target = read_options(&target_path);
    let mut values: HashMap<&str, &str> = source.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut changed = 0;
    let mut merged: Vec<(String, String)> = Vec::new();
    for (key, value) in &target {
        match values.remove(key.as_str()) {
            Some(new) => {
                if new != value {
                    changed += 1;
                }
                merged.push((key.clone(), new.to_string()));
            }
            None => merged.push((key.clone(), value.clone())),
        }
    }
    if target.is_empty() {
        // У сборки ещё нет настроек: версия формата — как у источника, иначе игра их не поймёт
        merged.extend(source_all.iter().filter(|(k, _)| k == "version").cloned());
    }
    for (key, value) in &source {
        if values.remove(key.as_str()).is_some() {
            merged.push((key.clone(), value.clone())); // Ключа у получателя не было (например, клавиша мода)
            changed += 1;
        }
    }
    let backup = if target_path.is_file() {
        let backup = PathBuf::from(format!("{}{OPTIONS_BACKUP_SUFFIX}", target_path.display()));
        fs::copy(&target_path, &backup)?;
        Some(backup)
    } else {
        None
    };
    fs::create_dir_all(target_dir)?;
    let tmp = target_path.with_extension("txt.tmp");
    fs::write(&tmp, merged.iter().map(|(k, v)| format!("{k}:{v}\n")).collect::<String>())?;
    fs::rename(&tmp, &target_path)?;
    Ok((changed, backup))
}

/// Возвращает options.txt как было до переноса (`backup` None — файла не было, перенесённый удаляется).
pub fn undo_options(target_dir: &Path, backup: Option<&Path>) -> Result<()> {
    let target_path = target_dir.join(OPTIONS_FILE);
    match backup {
        Some(backup) if backup.is_file() => {
            fs::copy(backup, &target_path)?;
        }
        None if target_path.is_file() => fs::remove_file(&target_path)?,
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn entry(file: &str, id: Option<&str>, version: &str, disabled: bool, dir: &Path) -> ModEntry {
        let path = dir.join(file);
        fs::write(&path, b"x").unwrap();
        ModEntry {
            path,
            file_name: file.into(),
            name: file.into(),
            project_id: id.map(str::to_string),
            local_version: version.into(),
            disabled,
            ..Default::default()
        }
    }

    #[test]
    fn integrity_finds_broken_empty_partial() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path();
        let mut good = zip::ZipWriter::new(fs::File::create(mods.join("good.jar")).unwrap());
        good.start_file("a.txt", zip::write::SimpleFileOptions::default()).unwrap();
        good.write_all(b"x").unwrap();
        good.finish().unwrap();
        fs::write(mods.join("broken.jar"), b"not a zip").unwrap();
        fs::write(mods.join("empty.jar"), b"").unwrap();
        fs::write(mods.join("new.jar.part"), b"half").unwrap();
        fs::write(mods.join("readme.txt"), b"x").unwrap();
        let result = check_integrity(mods, Content::Mods);
        assert_eq!(result.broken, [mods.join("broken.jar")]);
        assert_eq!(result.empty, [mods.join("empty.jar")]);
        assert_eq!(result.partial, [mods.join("new.jar.part")]);
        assert_eq!(result.all().len(), 3);
    }

    #[test]
    fn backups_usage_skips_hard_links_and_prune_keeps_latest() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        fs::create_dir_all(&mods).unwrap();
        fs::write(mods.join("live.jar"), vec![0u8; 1000]).unwrap();
        let root = transaction::transactions_root(&mods);
        for (name, size) in [("2026-01-01_00-00-00_000000", 300), ("2026-02-01_00-00-00_000000", 200)] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("old.jar"), vec![0u8; size]).unwrap();
        }
        fs::hard_link(mods.join("live.jar"), root.join("2026-02-01_00-00-00_000000").join("live.jar")).unwrap();
        assert_eq!(backups_usage(&mods).transactions, 500);
        // По размеру: удаляется самая старая, последняя остаётся
        assert_eq!(prune_backups(&mods, None, Some(250), 1), 1);
        assert!(!root.join("2026-01-01_00-00-00_000000").exists() && root.join("2026-02-01_00-00-00_000000").exists());
    }

    #[test]
    fn clone_copies_pack_without_backups() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a"), dir.path().join("b"));
        fs::create_dir_all(src.join("mods").join(transaction::BACKUP_DIR_NAME)).unwrap();
        fs::write(src.join("mods").join("m.jar"), b"x").unwrap();
        fs::write(src.join("mods").join(transaction::BACKUP_DIR_NAME).join("old.jar"), b"x").unwrap();
        fs::write(src.join("options.txt"), b"fov:1").unwrap();
        fs::create_dir_all(src.join("saves").join("World")).unwrap();
        assert_eq!(clone_game_dir(&src, &dst, false).unwrap(), ["mods", "options.txt"]);
        assert!(dst.join("mods/m.jar").exists() && !dst.join("mods").join(transaction::BACKUP_DIR_NAME).exists());
        assert!(!dst.join("saves").exists());
        assert!(clone_game_dir(&src, &dst, true).unwrap().contains(&"saves".to_string()));
    }

    #[test]
    fn compare_and_presets() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let left = vec![entry("a-1.jar", Some("A"), "1", false, d), entry("b.jar", Some("B"), "1", false, d), entry("c.jar", None, "1", false, d)];
        let right = vec![entry("a-2.jar", Some("A"), "2", false, d), entry("c.jar", None, "1", false, d), entry("d.jar", None, "1", true, d)];
        let diff = compare(&left, &right);
        assert_eq!(diff.only_left.iter().map(|e| e.file_name.as_str()).collect::<Vec<_>>(), ["b.jar"]);
        assert_eq!(diff.only_right.iter().map(|e| e.file_name.as_str()).collect::<Vec<_>>(), ["d.jar"]);
        assert_eq!((diff.different.len(), diff.same), (1, 1));

        assert_eq!(enabled_keys(&right), ["A", "c.jar"]);
        let (enable, disable) = preset_plan(&right, &["A".to_string(), "d.jar".to_string()]);
        assert_eq!(enable[0].file_name, "d.jar");
        assert_eq!(disable[0].file_name, "c.jar");
    }

    #[test]
    fn options_transfer_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join(OPTIONS_FILE), "version:3955\nkey_key.jump:key.keyboard.space\nfov:0.5\nresourcePacks:[\"x\"]\nkey_key.mod:key.keyboard.g\n").unwrap();
        fs::write(dst.join(OPTIONS_FILE), "version:3700\nfov:0.0\nkey_key.jump:key.keyboard.j\nlang:ru_ru\n").unwrap();
        assert_eq!(options_available(&src)[&OptionsCategory::Controls], 2);
        let (changed, backup) = transfer_options(&src, &dst, &[OptionsCategory::Controls]).unwrap();
        assert_eq!(changed, 2);
        assert_eq!(
            fs::read_to_string(dst.join(OPTIONS_FILE)).unwrap(),
            "version:3700\nfov:0.0\nkey_key.jump:key.keyboard.space\nlang:ru_ru\nkey_key.mod:key.keyboard.g\n"
        );
        undo_options(&dst, backup.as_deref()).unwrap();
        assert!(fs::read_to_string(dst.join(OPTIONS_FILE)).unwrap().contains("key.keyboard.j"));
        // У получателя нет файла: версия формата берётся у источника
        let fresh = dir.path().join("fresh");
        let (_, none) = transfer_options(&src, &fresh, &[OptionsCategory::Graphics]).unwrap();
        assert!(none.is_none());
        assert_eq!(fs::read_to_string(fresh.join(OPTIONS_FILE)).unwrap(), "version:3955\nfov:0.5\n");
        assert!(transfer_options(&fresh, &dst, &[OptionsCategory::Sound]).is_err());
    }
}
