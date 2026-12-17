//! Снимки сборки (как в `updater.py`): полная копия набора файлов папки — жёсткими ссылками, если можно
//! (копия почти не занимает места, пока исходный файл не удалён). Формат тот же, что у Python-версии:
//! `<папка>/ModUpdater_Backups/snapshots/<время>/manifest.json` + файлы.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::content::Content;
use crate::transaction::{self, Transaction, BACKUP_DIR_NAME, MANIFEST_NAME};

pub const SNAPSHOTS_DIR_NAME: &str = "snapshots";

/// Почему сделан снимок → подпись.
pub fn reason_title(reason: &str) -> &'static str {
    match reason {
        "manual" => tr!("создан вручную"),
        "update_all" => tr!("перед обновлением всех модов"),
        "replace_all" => tr!("перед заменой сборки"),
        "migrate" => tr!("перед переходом на другую версию игры"),
        "restore" => tr!("перед восстановлением снимка"),
        _ => "",
    }
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub dir: PathBuf,
    /// ISO-время создания
    pub created: String,
    pub reason: String,
    pub title: String,
    pub content: String,
    /// (имя файла, размер)
    pub files: Vec<(String, u64)>,
    pub total_size: u64,
}

pub fn snapshots_root(folder: &Path) -> PathBuf {
    folder.join(BACKUP_DIR_NAME).join(SNAPSHOTS_DIR_NAME)
}

fn link_or_copy(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::hard_link(source, target).or_else(|_| fs::copy(source, target).map(|_| ()))
}

fn content_files(folder: &Path, content: Content) -> Vec<String> {
    let Ok(read) = fs::read_dir(folder) else { return Vec::new() };
    let mut names: Vec<String> = read
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| content.matches(n))
        .collect();
    names.sort();
    names
}

/// Сохраняет текущий набор файлов. None — сохранять нечего.
pub fn create(folder: &Path, reason: &str, content: Content, title: &str) -> Result<Option<Snapshot>> {
    let files = content_files(folder, content);
    if files.is_empty() {
        return Ok(None);
    }
    let now = chrono::Local::now();
    let dir = transaction::make_unique_dir(&snapshots_root(folder).join(now.format("%Y-%m-%d_%H-%M-%S_%6f").to_string()))
        .context(tr!("не создаётся папка снимка"))?;
    let mut entries = Vec::new();
    let mut total = 0;
    for name in &files {
        let source = folder.join(name);
        link_or_copy(&source, &dir.join(name)).with_context(|| tr!("не копируется {0}", name))?;
        let size = fs::metadata(&source).map(|m| m.len()).unwrap_or(0);
        total += size;
        entries.push((name.clone(), size));
    }
    let manifest = json!({
        "created": now.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "reason": reason,
        "title": title,
        "content": content.key(),
        "files": entries.iter().map(|(n, s)| json!({"name": n, "size": s})).collect::<Vec<_>>(),
        "total_size": total,
    });
    fs::write(dir.join(MANIFEST_NAME), serde_json::to_vec_pretty(&manifest)?)?;
    Ok(Some(parse(dir, &manifest)))
}

fn parse(dir: PathBuf, m: &Value) -> Snapshot {
    let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let files: Vec<(String, u64)> = m
        .get("files")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| Some((f.get("name")?.as_str()?.to_string(), f.get("size").and_then(Value::as_u64).unwrap_or(0))))
                .collect()
        })
        .unwrap_or_default();
    Snapshot {
        dir,
        created: s("created"),
        reason: s("reason"),
        title: s("title"),
        content: s("content"),
        total_size: m.get("total_size").and_then(Value::as_u64).unwrap_or_else(|| files.iter().map(|(_, s)| s).sum()),
        files,
    }
}

/// Снимки папки, новые первыми.
pub fn list(folder: &Path) -> Vec<Snapshot> {
    let Ok(read) = fs::read_dir(snapshots_root(folder)) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = read.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.reverse();
    dirs.into_iter()
        .filter_map(|dir| {
            let raw = fs::read(dir.join(MANIFEST_NAME)).ok()?;
            let manifest: Value = serde_json::from_slice(&raw).ok()?;
            Some(parse(dir, &manifest))
        })
        .collect()
}

pub fn delete(snapshot: &Snapshot) -> std::io::Result<()> {
    fs::remove_dir_all(&snapshot.dir)
}

/// Удаляет старые автоматические снимки сверх лимита (созданные вручную не трогаются).
pub fn prune(folder: &Path, keep: usize) {
    for snapshot in list(folder).into_iter().filter(|s| s.reason != "manual").skip(keep) {
        let _ = delete(&snapshot);
    }
}

/// Возвращает папку к состоянию снимка. Текущие файлы уходят в операцию «восстановление снимка»,
/// поэтому и само восстановление можно отменить на странице «История». Возвращает ошибки.
pub fn restore(folder: &Path, snapshot: &Snapshot, content: Content) -> Vec<String> {
    let mut tx = Transaction::new(folder, "restore");
    let mut errors = Vec::new();
    for name in content_files(folder, content) {
        if let Err(e) = tx.backup_file(&folder.join(&name)) {
            errors.push(format!("{name}: {e:#}"));
        }
    }
    for (name, _) in &snapshot.files {
        let Ok(name) = transaction::safe_file_name(name) else { continue };
        let target = folder.join(&name);
        if target.exists() {
            continue;
        }
        match link_or_copy(&snapshot.dir.join(&name), &target) {
            Ok(()) => {
                let _ = tx.record_installed(&name);
            }
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_list_restore_prune() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path();
        fs::write(mods.join("a.jar"), b"A").unwrap();
        fs::write(mods.join("b.jar.disabled"), b"B").unwrap();
        fs::write(mods.join("notes.txt"), b"-").unwrap();
        let snap = create(mods, "manual", Content::Mods, "").unwrap().unwrap();
        assert_eq!(snap.files.len(), 2);
        assert_eq!(snap.total_size, 2);

        fs::remove_file(mods.join("a.jar")).unwrap();
        fs::write(mods.join("c.jar"), b"C").unwrap();
        let errors = restore(mods, &snap, Content::Mods);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(mods.join("a.jar").exists() && mods.join("b.jar.disabled").exists() && !mods.join("c.jar").exists());
        // Восстановление само откатывается: c.jar лежит в операции «restore»
        let ops = transaction::list(mods);
        assert_eq!(ops[0].manifest.kind, "restore");
        assert!(ops[0].manifest.backed_up.iter().any(|b| b.name == "c.jar"));

        for _ in 0..3 {
            create(mods, "update_all", Content::Mods, "").unwrap();
        }
        assert_eq!(list(mods).len(), 4);
        prune(mods, 1);
        let left = list(mods);
        assert_eq!(left.len(), 2);
        assert!(left.iter().any(|s| s.reason == "manual"));
        assert!(create(&mods.join("empty"), "manual", Content::Mods, "").unwrap().is_none());
    }
}
