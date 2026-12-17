//! Кэш сканирования (как `scanner.ModCache` Python-версии, база SQLite):
//! * `file_index` — SHA-1 и метаданные файла по (путь, размер, время изменения): неизменённые jar не перечитываются;
//! * `cf_fingerprint` — отпечатки CurseForge по SHA-1 (MurmurHash2 по всему файлу считать заново незачем);
//! * `mod_info` — ответ Modrinth о версии по SHA-1: если Modrinth недоступен, список показывается по запомненному.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{params, params_from_iter, Connection};
use serde_json::{json, Value};

use crate::config;
use crate::jar::JarMeta;
use crate::modrinth::Version;

/// Сведения о файле, запомненные при прошлом сканировании.
#[derive(Debug, Clone, PartialEq)]
pub struct FileRecord {
    pub size: u64,
    pub mtime_ns: i64,
    pub sha1: String,
    pub meta: JarMeta,
}

pub struct ScanCache {
    conn: Connection,
}

pub fn default_path() -> PathBuf {
    config::cache_dir().join("scan_cache.db")
}

/// Время изменения файла в наносекундах (как `st_mtime_ns`).
pub fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn meta_json(meta: &JarMeta) -> String {
    json!({
        "name": meta.name, "version": meta.version, "modrinth_id": meta.modrinth_id, "ids": meta.ids,
        "description": meta.description, "urls": meta.urls,
    })
    .to_string()
}

fn meta_from(text: &str) -> Option<JarMeta> {
    let v: Value = serde_json::from_str(text).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let list = |k: &str| -> Vec<String> {
        v.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
    };
    Some(JarMeta {
        name: s("name"),
        version: s("version"),
        modrinth_id: v.get("modrinth_id").and_then(Value::as_str).map(str::to_string),
        ids: list("ids"),
        description: s("description"),
        urls: list("urls"),
    })
}

/// SQLite ограничивает число параметров запроса — спрашиваем частями.
const CHUNK: usize = 500;

impl ScanCache {
    pub fn open(path: &Path) -> Result<ScanCache> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("не открывается {}", path.display()))?;
        // Кэш могут одновременно писать окно и фоновая проверка — ждём освобождения базы, а не падаем
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS mod_info (sha1 TEXT PRIMARY KEY, data TEXT);
             CREATE TABLE IF NOT EXISTS cf_fingerprint (sha1 TEXT PRIMARY KEY, fingerprint INTEGER);
             CREATE TABLE IF NOT EXISTS file_index (
                 path TEXT PRIMARY KEY, size INTEGER, mtime_ns INTEGER, sha1 TEXT, meta TEXT
             );",
        )?;
        Ok(ScanCache { conn })
    }

    /// Кэш в папке данных программы; не открылся — работаем без него.
    pub fn open_default() -> Option<ScanCache> {
        ScanCache::open(&default_path()).ok()
    }

    /// Запомненные файлы папки: путь → сведения.
    pub fn files_in(&self, dir: &Path) -> HashMap<PathBuf, FileRecord> {
        let mut out = HashMap::new();
        // Только файлы этой папки (не вложенных); сравнение в Rust — без экранирования шаблонов LIKE
        let Ok(mut stmt) = self.conn.prepare("SELECT path, size, mtime_ns, sha1, meta FROM file_index") else {
            return out;
        };
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
        });
        if let Ok(rows) = rows {
            for (path, size, mtime_ns, sha1, meta) in rows.flatten() {
                let path = PathBuf::from(path);
                if path.parent() != Some(dir) {
                    continue;
                }
                if let Some(meta) = meta_from(&meta) {
                    out.insert(path, FileRecord { size: size as u64, mtime_ns, sha1, meta });
                }
            }
        }
        out
    }

    pub fn put_files(&mut self, records: &[(PathBuf, FileRecord)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare("INSERT OR REPLACE INTO file_index (path, size, mtime_ns, sha1, meta) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for (path, r) in records {
                stmt.execute(params![path.to_string_lossy(), r.size as i64, r.mtime_ns, r.sha1, meta_json(&r.meta)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Убирает записи о файлах папки, которых больше нет.
    pub fn forget_missing(&mut self, dir: &Path, present: &[PathBuf]) -> Result<()> {
        let stale: Vec<PathBuf> = self.files_in(dir).into_keys().filter(|p| !present.contains(p)).collect();
        if stale.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for path in stale {
            tx.execute("DELETE FROM file_index WHERE path = ?1", [path.to_string_lossy()])?;
        }
        tx.commit()?;
        Ok(())
    }

    fn select<T>(&self, table: &str, value: &str, keys: &[String], read: impl Fn(&rusqlite::Row) -> rusqlite::Result<Option<T>>) -> HashMap<String, T> {
        let mut out = HashMap::new();
        for chunk in keys.chunks(CHUNK) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!("SELECT sha1, {value} FROM {table} WHERE sha1 IN ({marks})");
            let Ok(mut stmt) = self.conn.prepare(&sql) else { continue };
            let Ok(rows) = stmt.query_map(params_from_iter(chunk.iter()), |r| Ok((r.get::<_, String>(0)?, read(r)?))) else { continue };
            for (key, value) in rows.flatten() {
                if let Some(value) = value {
                    out.insert(key, value);
                }
            }
        }
        out
    }

    pub fn fingerprints(&self, sha1s: &[String]) -> HashMap<String, u32> {
        self.select("cf_fingerprint", "fingerprint", sha1s, |r| Ok(Some(r.get::<_, i64>(1)? as u32)))
    }

    pub fn put_fingerprints(&mut self, values: &HashMap<String, u32>) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (sha1, fp) in values {
            tx.execute("INSERT OR REPLACE INTO cf_fingerprint (sha1, fingerprint) VALUES (?1, ?2)", params![sha1, *fp as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn versions(&self, sha1s: &[String]) -> HashMap<String, Version> {
        self.select("mod_info", "data", sha1s, |r| Ok(serde_json::from_str(&r.get::<_, String>(1)?).ok()))
    }

    pub fn put_versions(&mut self, values: &HashMap<String, Version>) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (sha1, version) in values {
            tx.execute("INSERT OR REPLACE INTO mod_info (sha1, data) VALUES (?1, ?2)", params![sha1, serde_json::to_string(version)?])?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = ScanCache::open(&dir.path().join("c.db")).unwrap();
        let mods = dir.path().join("mo_ds");
        let meta = JarMeta { name: "A".into(), version: "1".into(), ids: vec!["a".into()], urls: vec!["u".into()], ..Default::default() };
        let rec = FileRecord { size: 5, mtime_ns: 7, sha1: "abc".into(), meta };
        cache.put_files(&[(mods.join("a.jar"), rec.clone()), (dir.path().join("moXds").join("b.jar"), rec.clone())]).unwrap();
        let got = cache.files_in(&mods);
        assert_eq!(got.len(), 1); // Только файлы этой папки
        assert_eq!(got[&mods.join("a.jar")], rec);
        cache.forget_missing(&mods, &[]).unwrap();
        assert!(cache.files_in(&mods).is_empty());

        cache.put_fingerprints(&HashMap::from([("abc".to_string(), u32::MAX)])).unwrap();
        assert_eq!(cache.fingerprints(&["abc".into(), "x".into()]), HashMap::from([("abc".to_string(), u32::MAX)]));
        let v = Version { id: "v".into(), project_id: "p".into(), ..Default::default() };
        cache.put_versions(&HashMap::from([("abc".to_string(), v.clone())])).unwrap();
        assert_eq!(cache.versions(&["abc".into()])["abc"], v);
    }
}
