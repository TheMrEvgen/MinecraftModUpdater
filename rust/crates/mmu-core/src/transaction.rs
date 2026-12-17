//! Журнал операций над папкой mods и откат.
//!
//! Формат совпадает с Python-версией (`updater.UpdateTransaction`):
//! `mods/ModUpdater_Backups/transactions/<время>/manifest.json` + перенесённые старые файлы.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const BACKUP_DIR_NAME: &str = "ModUpdater_Backups";
pub const TRANSACTIONS_DIR_NAME: &str = "transactions";
pub const MANIFEST_NAME: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackedUp {
    pub name: String,
    pub backup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Manifest {
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub installed: Vec<String>,
    #[serde(default)]
    pub backed_up: Vec<BackedUp>,
    #[serde(default)]
    pub rolled_back: bool,
    /// Поля, которые пишет Python-версия, а Rust пока не знает: сохраняются как есть
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

pub fn transactions_root(mods_dir: &Path) -> PathBuf {
    mods_dir.join(BACKUP_DIR_NAME).join(TRANSACTIONS_DIR_NAME)
}

/// Имя файла без путей и запрещённых символов: из ответа сервера нельзя выйти за пределы папки.
pub fn safe_file_name(name: &str) -> Result<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." || base.chars().any(|c| c < ' ' || r#"<>:"|?*"#.contains(c)) {
        bail!(tr!("недопустимое имя файла: {0}", format!("{:?}", name)));
    }
    Ok(base.to_string())
}

/// Новая папка `path` (или `path_2`, `path_3`…, если имя занято).
pub(crate) fn make_unique_dir(path: &Path) -> io::Result<PathBuf> {
    let mut candidate = path.to_path_buf();
    let mut counter = 2;
    loop {
        match fs::create_dir_all(candidate.parent().unwrap_or(Path::new("."))).and_then(|_| fs::create_dir(&candidate)) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                candidate = PathBuf::from(format!("{}_{counter}", path.display()));
                counter += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Одна операция. Папка журнала создаётся при первом изменении.
pub struct Transaction {
    mods_dir: PathBuf,
    dir: PathBuf,
    created_dir: bool,
    pub manifest: Manifest,
}

impl Transaction {
    pub fn new(mods_dir: &Path, kind: &str) -> Self {
        let now = chrono::Local::now();
        Self {
            mods_dir: mods_dir.to_path_buf(),
            dir: transactions_root(mods_dir).join(now.format("%Y-%m-%d_%H-%M-%S_%6f").to_string()),
            created_dir: false,
            manifest: Manifest {
                created: now.format("%Y-%m-%dT%H:%M:%S").to_string(),
                kind: kind.to_string(),
                ..Default::default()
            },
        }
    }

    pub fn is_empty(&self) -> bool {
        self.manifest.installed.is_empty() && self.manifest.backed_up.is_empty()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn ensure_dir(&mut self) -> Result<()> {
        if !self.created_dir {
            self.dir = make_unique_dir(&self.dir).context(tr!("не создаётся папка бэкапа"))?;
            self.created_dir = true;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let tmp = self.dir.join(format!("{MANIFEST_NAME}.tmp"));
        fs::write(&tmp, serde_json::to_vec_pretty(&self.manifest)?)?;
        fs::rename(&tmp, self.dir.join(MANIFEST_NAME))?;
        Ok(())
    }

    /// Переносит файл из mods в бэкап операции. Возвращает путь копии.
    pub fn backup_file(&mut self, path: &Path) -> Result<PathBuf> {
        self.ensure_dir()?;
        let name = path.file_name().context(tr!("путь без имени файла"))?.to_string_lossy().into_owned();
        let mut backup_name = name.clone();
        let mut counter = 1;
        while self.dir.join(&backup_name).exists() {
            backup_name = format!("{counter}_{name}");
            counter += 1;
        }
        let backup_path = self.dir.join(&backup_name);
        fs::rename(path, &backup_path).with_context(|| tr!("не переносится в бэкап: {0}", name))?;
        self.manifest.backed_up.push(BackedUp { name, backup: backup_name });
        self.save()?;
        Ok(backup_path)
    }

    /// Возвращает файл из бэкапа (если замена одного мода не удалась).
    pub fn restore_file(&mut self, backup_path: &Path, original: &Path) -> Result<()> {
        fs::rename(backup_path, original)?;
        let backup_name = backup_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.manifest.backed_up.retain(|b| b.backup != backup_name);
        self.save()
    }

    pub fn record_installed(&mut self, file_name: &str) -> Result<()> {
        self.ensure_dir()?;
        self.manifest.installed.push(file_name.to_string());
        self.save()
    }

    pub fn mods_dir(&self) -> &Path {
        &self.mods_dir
    }
}

/// Операция, которую можно откатить.
#[derive(Debug, Clone)]
pub struct Stored {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

/// Операции, которые ещё можно откатить, новые первыми.
pub fn list(mods_dir: &Path) -> Vec<Stored> {
    let root = transactions_root(mods_dir);
    let Ok(read) = fs::read_dir(&root) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = read.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.reverse();
    dirs.into_iter()
        .filter_map(|dir| {
            let raw = fs::read(dir.join(MANIFEST_NAME)).ok()?;
            let manifest: Manifest = serde_json::from_slice(&raw).ok()?;
            let useful = !manifest.rolled_back && !(manifest.installed.is_empty() && manifest.backed_up.is_empty());
            useful.then_some(Stored { dir, manifest })
        })
        .collect()
}

/// Откатывает операцию: удаляет поставленные ею файлы и возвращает старые. Возвращает список ошибок.
pub fn rollback(mods_dir: &Path, stored: &Stored) -> Vec<String> {
    let mut errors = Vec::new();
    for name in &stored.manifest.installed {
        let path = match safe_file_name(name) {
            Ok(n) => mods_dir.join(n),
            Err(e) => {
                errors.push(e.to_string());
                continue;
            }
        };
        if path.exists() {
            if let Err(e) = fs::remove_file(&path) {
                errors.push(tr!("Не удалось удалить {0}: {1}", name, e));
            }
        }
    }
    for entry in &stored.manifest.backed_up {
        let source = stored.dir.join(&entry.backup);
        let target = mods_dir.join(&entry.name);
        if !source.exists() {
            errors.push(tr!("Бэкап {0} не найден", entry.backup));
        } else if target.exists() {
            errors.push(tr!("Файл {0} уже существует в папке mods, восстановление пропущено", entry.name));
        } else if let Err(e) = fs::rename(&source, &target) {
            errors.push(tr!("Не удалось восстановить {0}: {1}", entry.name, e));
        }
    }
    if errors.is_empty() {
        let _ = fs::remove_dir_all(&stored.dir);
    } else {
        // Бэкап остаётся, но операция помечается, чтобы не откатывать её повторно
        let mut manifest = stored.manifest.clone();
        manifest.rolled_back = true;
        if let Err(e) = serde_json::to_vec_pretty(&manifest).map_err(io::Error::from)
            .and_then(|raw| fs::write(stored.dir.join(MANIFEST_NAME), raw))
        {
            errors.push(tr!("Не удалось обновить журнал операции: {0}", e));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(safe_file_name("sodium-0.6.jar").unwrap(), "sodium-0.6.jar");
        assert_eq!(safe_file_name("../../evil.jar").unwrap(), "evil.jar");
        assert_eq!(safe_file_name("C:\\x\\a.jar").unwrap(), "a.jar");
        assert!(safe_file_name("..").is_err());
        assert!(safe_file_name("a?.jar").is_err());
        assert!(safe_file_name("").is_err());
    }

    #[test]
    fn backup_install_and_rollback_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path();
        fs::write(mods.join("old.jar"), b"old").unwrap();

        let mut tx = Transaction::new(mods, "update");
        assert!(tx.is_empty());
        tx.backup_file(&mods.join("old.jar")).unwrap();
        fs::write(mods.join("new.jar"), b"new").unwrap();
        tx.record_installed("new.jar").unwrap();
        assert!(!mods.join("old.jar").exists());

        // Формат журнала понятен Python-версии
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(tx.dir().join(MANIFEST_NAME)).unwrap()).unwrap();
        assert_eq!(raw["kind"], "update");
        assert_eq!(raw["installed"][0], "new.jar");
        assert_eq!(raw["backed_up"][0]["name"], "old.jar");
        assert_eq!(raw["rolled_back"], false);

        let stored = list(mods);
        assert_eq!(stored.len(), 1);
        assert!(rollback(mods, &stored[0]).is_empty());
        assert_eq!(fs::read(mods.join("old.jar")).unwrap(), b"old");
        assert!(!mods.join("new.jar").exists());
        assert!(list(mods).is_empty());
    }

    #[test]
    fn reads_python_manifest_with_extra_fields() {
        let dir = tempfile::tempdir().unwrap();
        let tx_dir = transactions_root(dir.path()).join("2026-01-01_00-00-00_000001");
        fs::create_dir_all(&tx_dir).unwrap();
        fs::write(tx_dir.join(MANIFEST_NAME),
            r#"{"created":"2026-01-01T00:00:00","kind":"remove","installed":[],"backed_up":[{"name":"a.jar","backup":"a.jar"}],"rolled_back":false,"note":"x"}"#).unwrap();
        let stored = list(dir.path());
        assert_eq!(stored[0].manifest.kind, "remove");
        assert_eq!(stored[0].manifest.extra["note"], "x");
    }
}
