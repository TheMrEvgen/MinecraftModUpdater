//! Обслуживание поставленной сборки (как `modpack_repair.py` и `modpack_update.py` в Python-версии).
//!
//! Проверка сверяет сборку с её выпуском (тем, что поставлен, а не последним): файлы, которых нет, и файлы
//! с несовпавшей контрольной суммой качаются заново, пропавшие настройки сборки возвращаются, изменённые
//! пользователем — не трогаются. Выключенный мод остаётся выключенным.
//!
//! Обновление меняет только файлы сборки (по запомненному составу `modpack.json`): свои моды пользователя
//! остаются, настройку из сборки перезаписываем, только если пользователь её не менял. Всё заменённое уходит
//! в бэкап `ModUpdater_Backups/modpack_updates/<время>` с журналом в том же формате, что у Python-версии,
//! поэтому обновление отменяется любой из версий.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::hash;
use crate::modpack::{
    self, download_pack, download_to, installed_release, load_mrpack, load_state, override_map, prism_components, safe_relative,
    save_state, state_path, FileErrors, PackFile, PackPlan, PackRelease, Progress, STATE_DIR,
};

pub const DISABLED: &str = ".disabled";
pub const UPDATES_DIR: &str = "modpack_updates";
const CURSEFORGE_PREFIX: &str = "cf:";
const LAUNCHER_BACKUP: &str = "mmc-pack.json.launcher";

fn abs(game_dir: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(game_dir.to_path_buf(), |path, part| path.join(part))
}

/// Как файл сборки лежит на диске: как есть, выключенным (.disabled) или его нет.
pub fn on_disk(game_dir: &Path, relative: &str) -> Option<String> {
    [relative.to_string(), format!("{relative}{DISABLED}")].into_iter().find(|c| abs(game_dir, c).is_file())
}

fn check_hash(path: &Path, hashes: &std::collections::HashMap<String, String>) -> bool {
    hash::verify(path, hashes).unwrap_or(false)
}

fn read_member(plan: &PackPlan, member: &str) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(File::open(&plan.archive)?)?;
    let mut data = Vec::new();
    zip.by_name(member)?.read_to_end(&mut data)?;
    Ok(data)
}

fn sha1_bytes(data: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    format!("{:x}", Sha1::digest(data))
}

pub fn is_curseforge(state: &Value) -> bool {
    state["project_id"].as_str().is_some_and(|p| p.starts_with(CURSEFORGE_PREFIX))
}

/// План поставленного выпуска: из сохранённого архива, а если его нет или он от другого выпуска —
/// скачанный заново из каталога в `folder`.
pub fn installed_plan(agent: &ureq::Agent, state: &Value, folder: &Path, cancelled: &AtomicBool) -> Result<PackPlan> {
    if is_curseforge(state) {
        bail!("сборки CurseForge Rust-версия пока не обслуживает — откройте её в Python-версии");
    }
    let version = state["version"].as_str().unwrap_or("");
    if let Some(archive) = state["archive"].as_str().filter(|a| !a.is_empty()) {
        if let Ok(plan) = load_mrpack(Path::new(archive)) {
            if plan.version == version {
                return Ok(plan);
            }
        }
    }
    let release = installed_release(agent, state)?;
    let mut plan = load_mrpack(&download_pack(agent, &release, folder, cancelled)?)?;
    plan.source = Some(release);
    Ok(plan)
}

// --- Проверка и докачка ---

#[derive(Debug, Default)]
pub struct RepairPlan {
    /// Файлов сборки нет на диске
    pub missing: Vec<PackFile>,
    /// Есть, но контрольная сумма не совпала
    pub broken: Vec<PackFile>,
    /// Пропавшие настройки из сборки
    pub overrides: Vec<String>,
    /// Пропали файлы, которые автор разрешает качать только с сайта
    pub manual: Vec<PackFile>,
    pub checked: usize,
    /// Недостающие поля instance.cfg сборки Prism / MultiMC
    pub prism_cfg: Vec<String>,
}

impl RepairPlan {
    pub fn download(&self) -> Vec<&PackFile> {
        self.missing.iter().chain(&self.broken).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.broken.is_empty() && self.overrides.is_empty() && self.manual.is_empty() && self.prism_cfg.is_empty()
    }
}

/// Что не так со сборкой: каких файлов нет и какие испорчены (сверка по контрольным суммам).
pub fn plan_repair(plan: &PackPlan, game_dir: &Path, progress: Progress, cancelled: &AtomicBool) -> Result<RepairPlan> {
    let substitutes = load_state(game_dir).map(|s| s["substitutes"].clone()).unwrap_or(Value::Null);
    let mut repair = RepairPlan { checked: plan.files.len(), ..Default::default() };
    for (i, item) in plan.files.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            bail!("отменено");
        }
        progress(i, plan.files.len(), &format!("Проверяем {}", item.name));
        let current = on_disk(game_dir, &item.path);
        let substitute = substitutes[item.path.as_str()].as_str();
        if current.is_none() && substitute.is_some_and(|s| on_disk(game_dir, s).is_some()) {
            continue; // Заменён похожим файлом с Modrinth — на месте
        }
        match current {
            None if item.url.is_some() => repair.missing.push(item.clone()),
            None => repair.manual.push(item.clone()),
            Some(current) => {
                if item.url.is_some() && !item.hashes.is_empty() && !check_hash(&abs(game_dir, &current), &item.hashes) {
                    repair.broken.push(item.clone());
                }
            }
        }
    }
    repair.overrides = override_map(plan).into_keys().filter(|r| !abs(game_dir, r).is_file()).collect();
    repair.prism_cfg = modpack::missing_prism_cfg(game_dir);
    progress(plan.files.len(), plan.files.len(), "Проверка закончена");
    Ok(repair)
}

/// Качает недостающее и испорченное, возвращает пропавшие настройки, дописывает instance.cfg.
/// Возвращает не скачавшиеся файлы.
pub fn apply_repair(
    agent: &ureq::Agent,
    repair: &RepairPlan,
    plan: &PackPlan,
    game_dir: &Path,
    progress: Progress,
    cancelled: &AtomicBool,
) -> Result<FileErrors> {
    let mut errors = Vec::new();
    let download = repair.download();
    if !download.is_empty() {
        let work = game_dir.join(STATE_DIR).join(format!("repair-{}", chrono::Local::now().format("%Y%m%d%H%M%S%6f")));
        fs::create_dir_all(&work)?;
        let jobs: Vec<(&PackFile, PathBuf)> = download.iter().enumerate().map(|(i, f)| (*f, work.join(format!("{i}.bin")))).collect();
        let result = download_to(agent, &jobs, progress, cancelled).and_then(|failed| {
            for (item, part) in &jobs {
                if let Some((_, error)) = failed.iter().find(|(p, _)| *p == item.path) {
                    errors.push((item.path.clone(), error.clone()));
                    continue;
                }
                let relative = on_disk(game_dir, &item.path).unwrap_or_else(|| item.path.clone()); // Выключенный остаётся выключенным
                let dest = abs(game_dir, &relative);
                if let Some(dir) = dest.parent() {
                    fs::create_dir_all(dir)?;
                }
                fs::rename(part, &dest)?;
            }
            Ok(())
        });
        let _ = fs::remove_dir_all(&work);
        result?;
    }
    if !repair.overrides.is_empty() {
        progress(download.len(), download.len(), "Возвращаем настройки сборки…");
        let members = override_map(plan);
        for relative in &repair.overrides {
            let Some(member) = members.get(relative) else { continue };
            let dest = abs(game_dir, relative);
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&dest, read_member(plan, member)?)?;
        }
    }
    if !repair.prism_cfg.is_empty() {
        modpack::complete_prism_cfg(game_dir)?;
    }
    Ok(errors)
}

// --- Обновление до новой версии ---

#[derive(Debug, Default)]
pub struct UpdatePlan {
    /// Новые и изменившиеся файлы сборки
    pub download: Vec<PackFile>,
    /// Файлы старой версии, которых в новой нет (как лежат на диске)
    pub remove: Vec<String>,
    /// Настройки, которые запишем: новые или не изменённые пользователем
    pub overrides: Vec<String>,
    /// Настройки, которые пользователь менял, — остаются его
    pub kept: Vec<String>,
    /// Моды, добавленные пользователем, — не трогаем
    pub user_mods: Vec<String>,
    /// Файлы, которые уже есть, но в новой версии другие
    pub replaced: Vec<String>,
}

impl UpdatePlan {
    pub fn is_empty(&self) -> bool {
        self.download.is_empty() && self.remove.is_empty() && self.overrides.is_empty()
    }
}

pub fn plan_update(state: &Value, plan: &PackPlan, game_dir: &Path) -> Result<UpdatePlan> {
    let old_files: HashSet<String> = state["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let new_paths: HashSet<&str> = plan.files.iter().map(|f| f.path.as_str()).collect();
    let mut update = UpdatePlan::default();
    for item in plan.files.iter().filter(|f| f.url.is_some()) {
        let current = on_disk(game_dir, &item.path);
        let same = current.as_ref().is_some_and(|c| !item.hashes.is_empty() && check_hash(&abs(game_dir, c), &item.hashes));
        if !same {
            update.download.push(item.clone());
            if current.is_some() {
                update.replaced.push(item.path.clone());
            }
        }
    }
    let mut gone: Vec<&String> = old_files.iter().filter(|p| !new_paths.contains(p.as_str())).collect();
    gone.sort();
    update.remove = gone.iter().filter_map(|p| on_disk(game_dir, p)).collect();
    // Похожие файлы с Modrinth вместо ушедших из сборки — тоже убрать
    let substitutes = &state["substitutes"];
    update.remove.extend(gone.iter().filter_map(|p| substitutes[p.as_str()].as_str()).filter_map(|s| on_disk(game_dir, s)));
    let known = &state["overrides"];
    let mut zip = zip::ZipArchive::new(File::open(&plan.archive).context("не открывается архив сборки")?)?;
    for (relative, member) in override_map(plan) {
        let path = abs(game_dir, &relative);
        if !path.is_file() {
            update.overrides.push(relative);
            continue;
        }
        let current = hash::sha1(&path)?;
        let mut data = Vec::new();
        zip.by_name(&member)?.read_to_end(&mut data)?;
        if current == sha1_bytes(&data) {
            continue; // В новой версии та же настройка
        }
        if known[relative.as_str()].as_str() == Some(current.as_str()) {
            update.overrides.push(relative);
        } else {
            update.kept.push(relative);
        }
    }
    if let Ok(entries) = fs::read_dir(game_dir.join("mods")) {
        let mut names: Vec<String> = entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for name in names {
            let relative = format!("mods/{}", name.strip_suffix(DISABLED).unwrap_or(&name));
            if relative.ends_with(".jar") && !old_files.contains(&relative) && !new_paths.contains(relative.as_str()) {
                update.user_mods.push(name);
            }
        }
    }
    Ok(update)
}

/// Имя мода без версии: «sodium-fabric-0.6.13+mc1.21.1.jar» → «sodium-fabric».
pub fn mod_key(file_name: &str) -> String {
    let mut name = file_name.rsplit('/').next().unwrap_or(file_name).to_lowercase();
    for ending in [DISABLED, ".jar", ".zip"] {
        if let Some(stripped) = name.strip_suffix(ending) {
            name = stripped.to_string();
        }
    }
    let chars: Vec<char> = name.chars().collect();
    let cut = (0..chars.len()).find(|&i| {
        "-_+ ".contains(chars[i])
            && (chars.get(i + 1).is_some_and(char::is_ascii_digit)
                || (chars.get(i + 1) == Some(&'v') && chars.get(i + 2).is_some_and(char::is_ascii_digit)))
    });
    let key: String = chars[..cut.unwrap_or(chars.len())].iter().collect();
    let key = key.trim_matches(|c| c == '-' || c == '_' || c == ' ').to_string();
    if key.is_empty() { name } else { key }
}

/// Состав обновления: новые файлы, (было, стало) для обновляемых и уходящие из сборки.
#[derive(Debug, Default, PartialEq)]
pub struct UpdateSummary {
    pub added: Vec<String>,
    pub updated: Vec<(String, String)>,
    pub removed: Vec<String>,
}

fn base(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

pub fn describe_update(update: &UpdatePlan) -> UpdateSummary {
    let mut removed: Vec<(String, String, String)> = update.remove.iter().map(|p| (mod_key(p), dir_of(p).to_string(), p.clone())).collect();
    let mut summary = UpdateSummary::default();
    for item in &update.download {
        let key = (mod_key(&item.path), dir_of(&item.path).to_string());
        if let Some(i) = removed.iter().position(|(k, d, _)| (k, d) == (&key.0, &key.1)) {
            let (_, _, old) = removed.remove(i);
            summary.updated.push((base(&old), base(&item.path)));
        } else if update.replaced.contains(&item.path) {
            summary.updated.push((base(&item.path), format!("{} (файл изменился)", base(&item.path))));
        } else {
            summary.added.push(base(&item.path));
        }
    }
    summary.added.sort_by_key(|s| s.to_lowercase());
    summary.updated.sort_by_key(|(a, _)| a.to_lowercase());
    summary.removed = removed.into_iter().map(|(_, _, p)| base(&p)).collect();
    summary.removed.sort_by_key(|s| s.to_lowercase());
    summary
}

struct Journal {
    dir: PathBuf,
    data: Value,
}

impl Journal {
    fn save(&self) -> Result<()> {
        fs::write(self.dir.join("journal.json"), serde_json::to_string_pretty(&self.data)?)?;
        Ok(())
    }

    fn push(&mut self, list: &str, relative: &str) {
        if let Some(items) = self.data[list].as_array_mut() {
            items.push(relative.into());
        }
    }
}

/// Обновляет сборку по плану и возвращает папку бэкапа (для [`undo_update`]). Сначала всё скачивается — папка
/// игры пока не меняется; если хоть один файл не скачался или обновление отменили, сделанное откатывается.
/// У сборки Prism / MultiMC при смене версии игры или загрузчика переписывается mmc-pack.json.
pub fn apply_update(
    agent: &ureq::Agent,
    update: &UpdatePlan,
    plan: &PackPlan,
    game_dir: &Path,
    progress: Progress,
    cancelled: &AtomicBool,
) -> Result<PathBuf> {
    let previous = load_state(game_dir).unwrap_or(Value::Null);
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S_%6f").to_string();
    let dir = game_dir.join(STATE_DIR).join(UPDATES_DIR).join(&stamp);
    fs::create_dir_all(&dir)?;
    let mut journal = Journal {
        dir: dir.clone(),
        data: json!({"created": stamp, "from": previous["version"], "to": plan.version,
                     "added": [], "backed_up": [], "worlds": [], "state": previous}),
    };
    journal.save()?;
    let result = (|| -> Result<()> {
        let jobs: Vec<(&PackFile, PathBuf)> = update.download.iter().enumerate().map(|(i, f)| (f, dir.join(format!("{i}.bin")))).collect();
        let failed = download_to(agent, &jobs, progress, cancelled)?;
        if !failed.is_empty() {
            let list: Vec<String> = failed.iter().take(12).map(|(p, e)| format!("{p}: {e}")).collect();
            bail!("не скачались файлы:\n{}", list.join("\n"));
        }
        // Версия в лаунчере — до файлов: справочник Prism может быть недоступен, тогда сборку не трогаем
        let instance = game_dir.parent().filter(|p| p.join("mmc-pack.json").is_file()).map(Path::to_path_buf);
        let versions_changed = previous["game_version"].as_str() != plan.game_version.as_deref()
            || previous["loader_version"].as_str() != plan.loader_version.as_deref();
        let new_pack = match (&instance, versions_changed) {
            (Some(_), true) => Some(json!({"components": prism_components(agent, plan)?, "formatVersion": 1})),
            _ => None,
        };
        progress(jobs.len(), jobs.len(), "Обновляем файлы сборки…");
        for (item, part) in &jobs {
            put(&mut journal, game_dir, &item.path, &fs::read(part)?)?;
            let _ = fs::remove_file(part);
        }
        for relative in &update.remove {
            move_aside(&mut journal, game_dir, relative)?;
        }
        let members = override_map(plan);
        for relative in &update.overrides {
            if let Some(member) = members.get(relative) {
                put(&mut journal, game_dir, relative, &read_member(plan, member)?)?;
            }
        }
        if let (Some(instance), Some(pack)) = (instance, new_pack) {
            let file = instance.join("mmc-pack.json");
            fs::copy(&file, dir.join(LAUNCHER_BACKUP))?;
            journal.data["launcher_pack"] = file.display().to_string().into();
            journal.save()?;
            fs::write(&file, serde_json::to_string_pretty(&pack)?)?;
        }
        journal.save()
    })();
    if let Err(e) = result {
        let _ = journal.save();
        let _ = undo_update(&dir, game_dir);
        return Err(e);
    }
    let project = previous["project_id"].as_str().unwrap_or("");
    let title = previous["title"].as_str().unwrap_or("");
    save_state(plan, project, game_dir, title)?;
    Ok(dir)
}

fn move_aside(journal: &mut Journal, game_dir: &Path, relative: &str) -> Result<()> {
    let from = abs(game_dir, relative);
    if from.exists() {
        let to = abs(&journal.dir, relative);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&from, &to)?;
        journal.push("backed_up", relative);
    }
    Ok(())
}

fn put(journal: &mut Journal, game_dir: &Path, relative: &str, data: &[u8]) -> Result<()> {
    safe_relative(relative).context("путь за пределами папки игры")?;
    let mut relative = relative.to_string();
    if let Some(current) = on_disk(game_dir, &relative) {
        move_aside(journal, game_dir, &current)?;
        relative = current; // Выключенный пользователем мод остаётся выключенным
    }
    let dest = abs(game_dir, &relative);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, data)?;
    journal.push("added", &relative);
    Ok(())
}

/// Возвращает сборку к состоянию до обновления: новые файлы удаляются, прежние возвращаются из бэкапа.
pub fn undo_update(backup: &Path, game_dir: &Path) -> Result<()> {
    let journal: Value = serde_json::from_str(&fs::read_to_string(backup.join("journal.json"))?)?;
    let list = |key: &str| journal[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    for relative in list("added") {
        let _ = fs::remove_file(abs(game_dir, &relative));
    }
    for relative in list("worlds") {
        let _ = fs::remove_dir_all(abs(game_dir, &relative));
    }
    for relative in list("backed_up") {
        let from = abs(backup, &relative);
        if from.exists() {
            let to = abs(game_dir, &relative);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&from, &to)?;
        }
    }
    if let Some(file) = journal["launcher_pack"].as_str() {
        if backup.join(LAUNCHER_BACKUP).is_file() {
            fs::copy(backup.join(LAUNCHER_BACKUP), file)?;
        }
    }
    if journal["state"].is_object() {
        fs::write(state_path(game_dir), serde_json::to_string_pretty(&journal["state"])?)?;
    }
    fs::remove_dir_all(backup)?;
    Ok(())
}

/// Вышла ли новая версия сборки (для той же версии игры, если такая есть): новый выпуск или None.
pub fn check_update(agent: &ureq::Agent, state: &Value) -> Result<Option<PackRelease>> {
    if is_curseforge(state) {
        return Ok(None);
    }
    let project = state["project_id"].as_str().unwrap_or("");
    let latest = modpack::latest_release(agent, project, state["game_version"].as_str())?;
    Ok((!latest.version.is_empty() && !same_version(state, &latest)).then_some(latest))
}

pub use modpack::same_version;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn pack(dir: &Path, version: &str, files: &[(&str, &[u8])], overrides: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join(format!("pack-{version}.mrpack"));
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts: zip::write::SimpleFileOptions = Default::default();
        let items: Vec<Value> = files
            .iter()
            .map(|(p, data)| json!({"path": p, "hashes": {"sha1": sha1_bytes(data)}, "downloads": [format!("https://cdn/{p}")], "fileSize": data.len()}))
            .collect();
        zip.start_file("modrinth.index.json", opts).unwrap();
        let index = json!({"formatVersion": 1, "versionId": version, "name": "P", "files": items,
                           "dependencies": {"minecraft": "1.21.1", "fabric-loader": "0.16.5"}});
        zip.write_all(index.to_string().as_bytes()).unwrap();
        for (p, data) in overrides {
            zip.start_file(format!("overrides/{p}"), opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn write(game: &Path, relative: &str, data: &[u8]) {
        let path = abs(game, relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    #[test]
    fn repair_finds_missing_broken_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        let plan = load_mrpack(&pack(dir.path(), "1", &[("mods/a.jar", b"A"), ("mods/b.jar", b"B"), ("mods/c.jar", b"C")], &[("config/x.toml", b"x")])).unwrap();
        write(&game, "mods/a.jar", b"A");
        write(&game, "mods/b.jar.disabled", b"broken");
        let repair = plan_repair(&plan, &game, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(repair.checked, 3);
        assert_eq!(repair.missing.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["mods/c.jar"]);
        assert_eq!(repair.broken.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["mods/b.jar"]);
        assert_eq!(repair.overrides, ["config/x.toml"]);
        assert!(!repair.is_empty());
    }

    #[test]
    fn update_keeps_user_files_and_undoes() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        let old = load_mrpack(&pack(dir.path(), "1", &[("mods/sodium-0.5.jar", b"S5"), ("mods/gone-1.0.jar", b"G")],
                                    &[("config/a.toml", b"a1"), ("config/b.toml", b"b1")])).unwrap();
        write(&game, "mods/sodium-0.5.jar", b"S5");
        write(&game, "mods/gone-1.0.jar.disabled", b"G");
        write(&game, "mods/mine.jar", b"M");
        modpack::extract_overrides(&old, &game).unwrap();
        save_state(&old, "proj", &game, "Pack").unwrap();
        write(&game, "config/b.toml", b"user"); // Пользователь поменял настройку

        let new = load_mrpack(&pack(dir.path(), "2", &[("mods/sodium-0.6.jar", b"S6")],
                                    &[("config/a.toml", b"a2"), ("config/b.toml", b"b2"), ("config/c.toml", b"c")])).unwrap();
        let state = load_state(&game).unwrap();
        let update = plan_update(&state, &new, &game).unwrap();
        assert_eq!(update.download.len(), 1);
        assert_eq!(update.remove, ["mods/gone-1.0.jar.disabled", "mods/sodium-0.5.jar"]);
        assert_eq!(update.overrides, ["config/a.toml", "config/c.toml"]);
        assert_eq!(update.kept, ["config/b.toml"]);
        assert_eq!(update.user_mods, ["mine.jar"]);
        let summary = describe_update(&update);
        assert_eq!(summary.updated, [("sodium-0.5.jar".to_string(), "sodium-0.6.jar".to_string())]);
        assert_eq!(summary.removed, ["gone-1.0.jar.disabled"]);

        // Без сети: «скачанный» файл кладём в бэкап сами и применяем остальное
        let no_download = UpdatePlan { download: Vec::new(), ..update };
        let backup = apply_update(&ureq::Agent::new(), &no_download, &new, &game, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert!(!game.join("mods/sodium-0.5.jar").exists());
        assert_eq!(fs::read(game.join("config/a.toml")).unwrap(), b"a2");
        assert_eq!(fs::read(game.join("config/b.toml")).unwrap(), b"user");
        assert!(game.join("mods/mine.jar").exists());
        assert_eq!(load_state(&game).unwrap()["version"], "2");

        undo_update(&backup, &game).unwrap();
        assert_eq!(fs::read(game.join("mods/sodium-0.5.jar")).unwrap(), b"S5");
        assert!(game.join("mods/gone-1.0.jar.disabled").exists());
        assert_eq!(fs::read(game.join("config/a.toml")).unwrap(), b"a1");
        assert!(!game.join("config/c.toml").exists());
        assert_eq!(load_state(&game).unwrap()["version"], "1");
        assert!(!backup.exists());
    }

    #[test]
    fn mod_keys_and_versions() {
        assert_eq!(mod_key("mods/sodium-fabric-0.6.13+mc1.21.1.jar"), "sodium-fabric");
        assert_eq!(mod_key("Iris_v1.8.jar.disabled"), "iris");
        assert_eq!(mod_key("123.jar"), "123");
        let state = json!({"version": "1.24.1"});
        let r = |v: &str, f: &str| PackRelease { version: v.into(), filename: f.into(), ..Default::default() };
        assert!(same_version(&state, &r("FTB 1.24.1", "")));
        assert!(!same_version(&state, &r("1.24.10", "pack-1.24.10.zip")));
        assert!(same_version(&state, &r("x", "pack-1.24.1.zip")));
        assert!(same_version(&json!({"file_id": "abc", "version": "9"}), &PackRelease { id: "abc".into(), ..Default::default() }));
    }

    #[test]
    fn completes_prism_cfg() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("minecraft");
        fs::create_dir_all(&game).unwrap();
        fs::write(dir.path().join("mmc-pack.json"), "{}").unwrap();
        fs::write(dir.path().join("instance.cfg"), "[General]\nname=X\nAutomaticJava=false\n\n[Other]\na=1\n").unwrap();
        let missing = modpack::missing_prism_cfg(&game);
        assert!(missing.contains(&"uuid".to_string()) && !missing.contains(&"AutomaticJava".to_string()));
        assert_eq!(modpack::complete_prism_cfg(&game).unwrap(), missing.len());
        let text = fs::read_to_string(dir.path().join("instance.cfg")).unwrap();
        assert!(text.contains("AutomaticJava=false") && text.contains("uuid="));
        assert!(text.find("uuid=").unwrap() < text.find("[Other]").unwrap());
        assert!(modpack::missing_prism_cfg(&game).is_empty());
    }
}
