//! Скачивание и замена модов. Старый файл не трогается, пока новый не скачан и не сверен по хешу;
//! если замена не удалась, старый возвращается на место.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};

use crate::downloads::Job;
use crate::hash;
use crate::jar::DISABLED_SUFFIX;
use crate::model::ModEntry;
use crate::transaction::{safe_file_name, Transaction};

const PARALLEL_DOWNLOADS: usize = 4;

/// Скачанный файл: (временный путь, итоговый путь) или причина неудачи.
type Prepared = std::result::Result<(PathBuf, PathBuf), Outcome>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Updated { from: String, to: String },
    DownloadError(String),
    HashMismatch,
    ReplaceError(String),
    Cancelled,
}

impl Outcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, Outcome::Updated { .. })
    }
}

/// Скачивает `url` в `dest` (через `dest.part`) и сверяет хеши. `progress(скачано, всего)`.
pub fn download(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected: &HashMap<String, String>,
    progress: &dyn Fn(u64, u64),
    cancelled: &AtomicBool,
) -> Result<()> {
    download_tracked(agent, url, dest, expected, progress, cancelled, None)
}

/// То же с учётом на странице «Загрузки»: `track` — загрузка и ключ файла в ней. На паузе поток ждёт,
/// а после неё докачивает файл с того же места (если сервер умеет).
pub fn download_tracked(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected: &HashMap<String, String>,
    progress: &dyn Fn(u64, u64),
    cancelled: &AtomicBool,
    track: Option<(&Job, &str)>,
) -> Result<()> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let result = (|| -> Result<()> {
        if let Some((job, key)) = track {
            job.file_started(key);
        }
        let response = agent.get(url).call().with_context(|| tr!("не скачивается {0}", url))?;
        let mut total = response.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut reader = response.into_reader();
        let mut out = File::create(&part)?;
        let mut buf = vec![0u8; 128 * 1024];
        let mut done = 0u64;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                bail!(tr!("отменено"));
            }
            if let Some((job, key)) = track.filter(|(j, _)| j.wait_if_paused()) {
                if cancelled.load(Ordering::Relaxed) {
                    bail!(tr!("отменено"));
                }
                // После паузы соединение могло закрыться — открываем заново с того же места
                let response = agent.get(url).set("Range", &format!("bytes={done}-")).call().with_context(|| tr!("не скачивается {0}", url))?;
                if response.status() != 206 {
                    use std::io::Seek;
                    out.set_len(0)?;
                    out.seek(std::io::SeekFrom::Start(0))?;
                    done = 0;
                    job.file_reset(key);
                    total = response.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(total);
                }
                reader = response.into_reader();
                continue;
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            done += n as u64;
            progress(done, total);
            if let Some((job, key)) = track {
                job.file_progress(key, done, total);
            }
        }
        out.sync_all()?;
        drop(out);
        if !hash::verify(&part, expected)? {
            bail!(HashMismatch);
        }
        fs::rename(&part, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

#[derive(Debug)]
struct HashMismatch;

impl std::fmt::Display for HashMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr!("хеш скачанного файла не совпал"))
    }
}

impl std::error::Error for HashMismatch {}

/// Занят ли файл (игра запущена): Windows не даёт переименовать открытый Java jar.
pub fn is_locked(path: &Path) -> bool {
    let probe = PathBuf::from(format!("{}.mmu-lock-check", path.display()));
    match fs::rename(path, &probe) {
        Ok(()) => fs::rename(&probe, path).is_err(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Файлы из списка, которые сейчас заняты.
pub fn locked_files<'a>(entries: impl IntoIterator<Item = &'a ModEntry>) -> Vec<String> {
    entries.into_iter().filter(|e| is_locked(&e.path)).map(|e| e.file_name.clone()).collect()
}

/// Заменяет старый файл мода скачанным `downloaded` с записью в журнал.
fn replace(entry: &ModEntry, downloaded: &Path, final_path: &Path, tx: &mut Transaction) -> Result<()> {
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = (|| -> Result<()> {
        let same = entry.path.to_string_lossy().to_lowercase() == final_path.to_string_lossy().to_lowercase();
        if entry.path.exists() && !same {
            backups.push((tx.backup_file(&entry.path)?, entry.path.clone()));
        }
        if final_path.exists() {
            backups.push((tx.backup_file(final_path)?, final_path.to_path_buf()));
        }
        fs::rename(downloaded, final_path)?;
        let name = final_path.file_name().unwrap().to_string_lossy();
        tx.record_installed(&name)?;
        Ok(())
    })();
    if result.is_err() {
        for (backup, original) in backups.into_iter().rev() {
            let _ = tx.restore_file(&backup, &original);
        }
        let _ = fs::remove_file(downloaded);
    }
    result
}

/// Обновляет моды: скачивает параллельно во временные файлы, затем по очереди заменяет.
/// `progress(готово, всего, имя)`. Возвращает результат для каждого мода в том же порядке.
pub fn update_all(
    agent: &ureq::Agent,
    entries: &[&ModEntry],
    mods_dir: &Path,
    tx: &mut Transaction,
    progress: &(dyn Fn(usize, usize, &str) + Sync),
    cancelled: &AtomicBool,
) -> Vec<Outcome> {
    let total = entries.len();
    let staging = mods_dir.join(crate::transaction::BACKUP_DIR_NAME).join("downloads");
    let _ = fs::create_dir_all(&staging);
    let downloaded: Mutex<Vec<Option<Prepared>>> = Mutex::new(vec![None; total]);
    let job = crate::downloads::current();
    let keys: Vec<String> = entries.iter().enumerate().map(|(i, e)| format!("{i}:{}", e.file_name)).collect();
    if let Some(job) = &job {
        for (entry, key) in entries.iter().zip(&keys) {
            let size = entry.latest.as_ref().and_then(|v| v.primary_file()).map(|f| f.size).unwrap_or(0);
            job.add_file(key, &entry.name, size);
        }
    }
    let next = AtomicUsize::new(0);
    let finished = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..PARALLEL_DOWNLOADS.min(total.max(1)) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= total {
                    break;
                }
                let entry = entries[i];
                let track = job.as_deref().map(|j| (j, keys[i].as_str()));
                let result = prepare_one(agent, entry, mods_dir, &staging, cancelled, track);
                if let Some((job, key)) = track {
                    match &result {
                        Ok(_) => job.file_done(key, None, false),
                        Err(Outcome::Cancelled) => job.file_done(key, None, true),
                        Err(Outcome::DownloadError(e) | Outcome::ReplaceError(e)) => job.file_done(key, Some(e), false),
                        Err(_) => job.file_done(key, Some(tr!("хеш скачанного файла не совпал")), false),
                    }
                }
                downloaded.lock().unwrap()[i] = Some(result);
                progress(finished.fetch_add(1, Ordering::SeqCst) + 1, total, &entry.name);
            });
        }
    });

    let downloaded = downloaded.into_inner().unwrap();
    let outcomes = entries
        .iter()
        .zip(downloaded)
        .map(|(entry, result)| match result.unwrap_or(Err(Outcome::Cancelled)) {
            Err(outcome) => outcome,
            Ok(_) if cancelled.load(Ordering::Relaxed) => Outcome::Cancelled,
            Ok((temp, final_path)) => match replace(entry, &temp, &final_path, tx) {
                Ok(()) => Outcome::Updated {
                    from: entry.current_version().to_string(),
                    to: entry.new_version().unwrap_or_default().to_string(),
                },
                Err(e) => Outcome::ReplaceError(format!("{e:#}")),
            },
        })
        .collect();
    let _ = fs::remove_dir_all(&staging);
    outcomes
}

fn prepare_one(
    agent: &ureq::Agent,
    entry: &ModEntry,
    mods_dir: &Path,
    staging: &Path,
    cancelled: &AtomicBool,
    track: Option<(&Job, &str)>,
) -> Prepared {
    if cancelled.load(Ordering::Relaxed) {
        return Err(Outcome::Cancelled);
    }
    let file = entry.latest.as_ref().and_then(|v| v.primary_file()).ok_or(Outcome::DownloadError(tr!("нет файла").into()))?;
    let mut name = safe_file_name(&file.filename).map_err(|e| Outcome::DownloadError(e.to_string()))?;
    if entry.disabled {
        name.push_str(DISABLED_SUFFIX); // Обновление выключенного мода не включает его
    }
    let temp = staging.join(&name);
    match download_tracked(agent, &file.url, &temp, &file.hashes, &|_, _| {}, cancelled, track) {
        Ok(()) => Ok((temp, mods_dir.join(&name))),
        Err(_) if cancelled.load(Ordering::Relaxed) => Err(Outcome::Cancelled),
        Err(e) if e.downcast_ref::<HashMismatch>().is_some() => Err(Outcome::HashMismatch),
        Err(e) => Err(Outcome::DownloadError(format!("{e:#}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Status;
    use crate::modrinth::{Version, VersionFile};

    /// Медленный локальный сервер с докачкой (Range): отдаёт `body` кусками.
    fn slow_server(body: Vec<u8>) -> String {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.jar", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let body = body.clone();
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut from = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                            from = v.trim().trim_end_matches('-').parse().unwrap_or(0);
                        }
                    }
                    let mut out = stream;
                    let head = if from > 0 {
                        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\n\r\n", body.len() - from, from, body.len() - 1, body.len())
                    } else {
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len())
                    };
                    if out.write_all(head.as_bytes()).is_err() {
                        return;
                    }
                    for chunk in body[from..].chunks(32 * 1024) {
                        if out.write_all(chunk).is_err() {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                });
            }
        });
        url
    }

    #[test]
    fn pause_and_resume_continue_the_same_file() {
        let body: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let dir = std::env::temp_dir().join(format!("mmu-pause-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.bin");
        fs::write(&source, &body).unwrap();
        let expected = HashMap::from([("sha1".to_string(), hash::sha1(&source).unwrap())]);
        let url = slow_server(body.clone());
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let job = crate::downloads::manager().start("тест", "mods", cancel.clone());
        job.add_file("f", "file.jar", 0);
        let pauser = job.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            pauser.pause();
            std::thread::sleep(std::time::Duration::from_millis(400));
            pauser.resume();
        });
        let dest = dir.join("file.jar");
        let agent = ureq::AgentBuilder::new().build();
        download_tracked(&agent, &url, &dest, &expected, &|_, _| {}, &cancel, Some((&job, "f"))).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert_eq!(job.totals().bytes, body.len() as u64);
        let _ = fs::remove_dir_all(&dir);
    }

    fn entry(path: PathBuf, new_name: &str) -> ModEntry {
        ModEntry {
            file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            name: "Test".into(),
            local_version: "1".into(),
            project_id: Some("p".into()),
            latest: Some(Version {
                version_number: "2".into(),
                files: vec![VersionFile { filename: new_name.into(), url: "http://127.0.0.1:9/x".into(), ..Default::default() }],
                ..Default::default()
            }),
            status: Status::UpdateAvailable,
            ..Default::default()
        }
    }

    #[test]
    fn replace_backs_up_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path();
        fs::write(mods.join("mod-1.jar"), b"old").unwrap();
        let temp = mods.join("downloaded.tmp");
        fs::write(&temp, b"new").unwrap();
        let e = entry(mods.join("mod-1.jar"), "mod-2.jar");
        let mut tx = Transaction::new(mods, "update");
        replace(&e, &temp, &mods.join("mod-2.jar"), &mut tx).unwrap();
        assert!(!mods.join("mod-1.jar").exists());
        assert_eq!(fs::read(mods.join("mod-2.jar")).unwrap(), b"new");
        assert_eq!(tx.manifest.installed, ["mod-2.jar"]);
        assert_eq!(tx.manifest.backed_up[0].name, "mod-1.jar");
    }

    #[test]
    fn failed_download_keeps_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path();
        fs::write(mods.join("mod-1.jar"), b"old").unwrap();
        let e = entry(mods.join("mod-1.jar"), "mod-2.jar");
        let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(2)).build();
        let mut tx = Transaction::new(mods, "update");
        let outcomes = update_all(&agent, &[&e], mods, &mut tx, &|_, _, _| {}, &AtomicBool::new(false));
        assert!(matches!(outcomes[0], Outcome::DownloadError(_)), "{outcomes:?}");
        assert_eq!(fs::read(mods.join("mod-1.jar")).unwrap(), b"old");
        assert!(tx.is_empty());
    }

    #[test]
    fn unlocked_file_is_not_locked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jar");
        fs::write(&path, b"x").unwrap();
        assert!(!is_locked(&path));
        assert!(path.exists());
    }
}
