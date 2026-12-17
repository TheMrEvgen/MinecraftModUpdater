//! Обновление самой программы из выпусков на GitHub (как `self_update.py`, но для Rust-версии).
//!
//! Выпуск Rust-версии — тег `rust-v…` с файлами `ModUpdater-rs.exe` и `ModUpdater-rs.exe.sha256`
//! (собирает `.github/workflows/rust.yml`). Порядок: [`check`] → [`download`] (с проверкой SHA-256) →
//! [`replace_executable`] → перезапуск. Запущенный .exe Windows не даёт перезаписать, но даёт переименовать:
//! старый файл становится `*.old` и удаляется при следующем запуске ([`cleanup_old`]) — так же убирается
//! `ModUpdater.exe.old`, оставшийся после перехода с Python-версии.
//!
//! Кому что предлагаем: стабильной версии — только стабильные; бете — беты, rc и стабильные; alpha — всё новее.

use std::cmp::Ordering;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const REPOSITORY: &str = "TheMrEvgen/MinecraftModUpdater";
pub const TAG_PREFIX: &str = "rust-v";
pub const EXE_ASSET: &str = "ModUpdater-rs.exe";
pub const CHECKSUM_ASSET: &str = "ModUpdater-rs.exe.sha256";
pub const OLD_SUFFIX: &str = ".old";
/// Автоматическая проверка — не чаще раза в 12 часов
pub const CHECK_INTERVAL_SECS: f64 = 12.0 * 3600.0;

/// Версия вида 4.0.0, 4.0.0-beta.2 (сравнение как в SemVer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppVersion {
    pub core: Vec<u64>,
    pub pre: Vec<String>,
}

impl AppVersion {
    pub fn parse(text: &str) -> Option<AppVersion> {
        let text = text.trim().trim_start_matches(TAG_PREFIX).trim_start_matches(['v', 'V']);
        let text = text.split('+').next()?;
        let (core, pre) = text.split_once('-').unwrap_or((text, ""));
        let mut core: Vec<u64> = core.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
        if core.is_empty() || core.len() > 4 {
            return None;
        }
        // 4.1 = 4.1.0 = 4.1.0.0: сравнение и равенство не зависят от записи
        core.resize(core.len().max(3), 0);
        while core.len() > 3 && core.last() == Some(&0) {
            core.pop();
        }
        let pre = if pre.is_empty() { Vec::new() } else { pre.split('.').map(str::to_lowercase).collect() };
        Some(AppVersion { core, pre })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    /// Стадия: alpha / beta / rc; у стабильной — пусто.
    pub fn stage(&self) -> &str {
        self.pre.first().map(String::as_str).unwrap_or("")
    }
}

impl PartialOrd for AppVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AppVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let len = self.core.len().max(other.core.len());
        for i in 0..len {
            let (a, b) = (self.core.get(i).copied().unwrap_or(0), other.core.get(i).copied().unwrap_or(0));
            if a != b {
                return a.cmp(&b);
            }
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            _ => {}
        }
        for (a, b) in self.pre.iter().zip(&other.pre) {
            let order = match (a.parse::<u64>(), b.parse::<u64>()) {
                (Ok(x), Ok(y)) => x.cmp(&y),
                (Ok(_), Err(_)) => Ordering::Less,
                (Err(_), Ok(_)) => Ordering::Greater,
                _ => a.cmp(b),
            };
            if order != Ordering::Equal {
                return order;
            }
        }
        self.pre.len().cmp(&other.pre.len())
    }
}

#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    pub tag: String,
    pub notes: String,
    pub page_url: String,
    pub exe_url: String,
    pub checksum_url: String,
    pub size: u64,
    pub prerelease: bool,
}

/// Предлагать ли выпуск этой версии пользователю текущей.
pub fn offered(version: &AppVersion, current: &AppVersion) -> bool {
    if version <= current {
        return false;
    }
    if !version.is_prerelease() {
        return true;
    }
    // Стабильной версии — только стабильные; alpha — только тем, у кого alpha
    current.is_prerelease() && (version.stage() != "alpha" || current.stage() == "alpha")
}

/// Самый новый подходящий выпуск новее текущей версии (с нужными файлами), иначе None.
pub fn pick_release(releases: &[Value], current: &str) -> Option<Release> {
    let current = AppVersion::parse(current)?;
    let mut best: Option<(AppVersion, &Value)> = None;
    for release in releases {
        if release.get("draft").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let tag = release.get("tag_name").and_then(Value::as_str).unwrap_or("");
        if !tag.starts_with(TAG_PREFIX) {
            continue; // Выпуски Python-версии (v…)
        }
        let Some(version) = AppVersion::parse(tag) else { continue };
        if !offered(&version, &current) || asset(release, EXE_ASSET).is_none() || asset(release, CHECKSUM_ASSET).is_none() {
            continue;
        }
        if best.as_ref().is_none_or(|(b, _)| version > *b) {
            best = Some((version, release));
        }
    }
    let (_, release) = best?;
    let s = |k: &str| release.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let exe = asset(release, EXE_ASSET)?;
    Some(Release {
        version: s("tag_name").trim_start_matches(TAG_PREFIX).to_string(),
        tag: s("tag_name"),
        notes: s("body"),
        page_url: s("html_url"),
        exe_url: exe.get("browser_download_url").and_then(Value::as_str)?.to_string(),
        checksum_url: asset(release, CHECKSUM_ASSET)?.get("browser_download_url").and_then(Value::as_str)?.to_string(),
        size: exe.get("size").and_then(Value::as_u64).unwrap_or(0),
        prerelease: release.get("prerelease").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn asset<'a>(release: &'a Value, name: &str) -> Option<&'a Value> {
    release.get("assets")?.as_array()?.iter().find(|a| a.get("name").and_then(Value::as_str) == Some(name))
}

/// Новый выпуск на GitHub или None. Сетевые ошибки пробрасываются.
pub fn check(agent: &ureq::Agent, current: &str) -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=50");
    let releases: Vec<Value> = agent
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .context(tr!("GitHub не ответил"))?
        .into_json()
        .context(tr!("ответ GitHub"))?;
    Ok(pick_release(&releases, current))
}

/// Пора ли проверять снова (last — время прошлой проверки, секунды Unix).
pub fn needs_check(last: f64, now: f64) -> bool {
    last <= 0.0 || now - last >= CHECK_INTERVAL_SECS
}

/// Первое слово файла .sha256 (формат sha256sum: «хэш  имя»).
pub fn parse_checksum(text: &str) -> Result<String> {
    let value = text.split_whitespace().next().unwrap_or("").to_lowercase();
    ensure!(value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit()), tr!("Некорректный файл контрольной суммы выпуска."));
    Ok(value)
}

/// Скачивает новый .exe в folder и проверяет SHA-256. Возвращает путь к файлу.
pub fn download(
    agent: &ureq::Agent,
    release: &Release,
    folder: &Path,
    progress: &dyn Fn(u64, u64),
    cancelled: &AtomicBool,
) -> Result<PathBuf> {
    let checksum = agent.get(&release.checksum_url).call().context(tr!("контрольная сумма не скачалась"))?.into_string()?;
    let expected = parse_checksum(&checksum)?;
    fs::create_dir_all(folder)?;
    let target = folder.join(format!("ModUpdater-{}.exe", release.version));
    let part = target.with_extension("exe.part");
    let result = (|| -> Result<()> {
        let response = agent.get(&release.exe_url).call().context(tr!("программа не скачалась"))?;
        let total = response.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(release.size);
        let mut reader = response.into_reader();
        let mut file = fs::File::create(&part)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        loop {
            if cancelled.load(AtomicOrdering::Relaxed) {
                bail!(tr!("Обновление отменено"));
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            done += n as u64;
            progress(done, total);
        }
        file.flush()?;
        drop(file);
        ensure!(
            hex::encode(hasher.finalize()) == expected,
            tr!("Контрольная сумма не совпала — файл повреждён при загрузке. Попробуйте ещё раз."));
        fs::rename(&part, &target)?;
        Ok(())
    })();
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    result.map(|_| target)
}

/// Ставит new_exe на место current_exe. Старый файл переименовывается в *.old (его путь возвращается).
pub fn replace_executable(new_exe: &Path, current_exe: &Path) -> Result<PathBuf> {
    let mut old = PathBuf::from(format!("{}{OLD_SUFFIX}", current_exe.display()));
    if old.exists() && fs::remove_file(&old).is_err() {
        // Старый .old ещё занят — берём другое имя
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        old = PathBuf::from(format!("{}.{stamp}{OLD_SUFFIX}", current_exe.display()));
    }
    fs::rename(current_exe, &old).with_context(|| tr!("не переименовывается {0}", current_exe.display()))?;
    let placed = fs::rename(new_exe, current_exe).or_else(|_| fs::copy(new_exe, current_exe).map(|_| {
        let _ = fs::remove_file(new_exe); // Папки на разных дисках — копируем
    }));
    if let Err(e) = placed {
        let _ = fs::rename(&old, current_exe); // Возвращаем как было
        return Err(e).context(tr!("новая версия не поставилась на место старой"));
    }
    Ok(old)
}

/// Удаляет *.old рядом с программой, оставшиеся после обновления или перехода. Возвращает число удалённых.
pub fn cleanup_old(current_exe: &Path) -> usize {
    let (Some(folder), Some(name)) = (current_exe.parent(), current_exe.file_name()) else { return 0 };
    let name = name.to_string_lossy().to_lowercase();
    let Ok(entries) = fs::read_dir(folder) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().to_lowercase();
        // Своё имя и имя Python-версии (после перехода новая версия стоит на её месте под тем же именем)
        let ours = file.starts_with(&format!("{name}.")) || file.starts_with("modupdater.exe.");
        if ours && file.ends_with(OLD_SUFFIX) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Куда скачиваются обновления.
pub fn downloads_folder() -> PathBuf {
    crate::config::data_dir().join("updates")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v(text: &str) -> AppVersion {
        AppVersion::parse(text).unwrap()
    }

    #[test]
    fn versions_order() {
        assert!(v("4.0.0-alpha.1") < v("4.0.0-alpha.2"));
        assert!(v("4.0.0-alpha.10") > v("4.0.0-alpha.9"));
        assert!(v("4.0.0-alpha.2") < v("4.0.0-beta.1"));
        assert!(v("4.0.0-beta.3") < v("4.0.0-rc.1"));
        assert!(v("4.0.0-rc.1") < v("4.0.0"));
        assert!(v("4.0.0") < v("4.0.1-alpha.1"));
        assert_eq!(v("rust-v4.1"), v("4.1.0"));
        assert!(AppVersion::parse("rust-vnext").is_none());
    }

    #[test]
    fn who_gets_what() {
        assert!(offered(&v("4.0.0-alpha.2"), &v("4.0.0-alpha.1")));
        assert!(offered(&v("4.0.0-beta.1"), &v("4.0.0-alpha.2")));
        assert!(!offered(&v("4.0.1-alpha.1"), &v("4.0.0-beta.1"))); // Бете alpha не предлагаем
        assert!(offered(&v("4.0.0"), &v("4.0.0-rc.1")));
        assert!(!offered(&v("4.1.0-beta.1"), &v("4.0.0"))); // Стабильной — только стабильные
        assert!(offered(&v("4.1.0"), &v("4.0.0")));
        assert!(!offered(&v("4.0.0"), &v("4.0.0")));
    }

    #[test]
    fn pick() {
        let rel = |tag: &str, with_assets: bool| {
            let assets = if with_assets {
                json!([{"name": EXE_ASSET, "browser_download_url": format!("https://x/{tag}.exe"), "size": 5},
                       {"name": CHECKSUM_ASSET, "browser_download_url": "https://x/sum"}])
            } else {
                json!([])
            };
            json!({"tag_name": tag, "draft": false, "prerelease": tag.contains('-'), "assets": assets, "body": "notes"})
        };
        let releases = vec![rel("v3.9.0", true), rel("rust-v4.0.0-alpha.3", true), rel("rust-v4.0.0-beta.1", false), rel("rust-v4.0.0-alpha.2", true)];
        let found = pick_release(&releases, "4.0.0-alpha.1").unwrap();
        assert_eq!(found.version, "4.0.0-alpha.3");
        assert_eq!(found.exe_url, "https://x/rust-v4.0.0-alpha.3.exe");
        assert!(pick_release(&releases, "4.0.0-alpha.3").is_none());
        assert!(pick_release(&releases, "4.0.0").is_none());
    }

    #[test]
    fn checksum_and_replace() {
        assert!(parse_checksum("abc").is_err());
        let hash = "a".repeat(64);
        assert_eq!(parse_checksum(&format!("{}  ModUpdater-rs.exe\n", hash.to_uppercase())).unwrap(), hash);

        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("ModUpdater.exe");
        let new = dir.path().join("new.exe");
        fs::write(&current, b"old").unwrap();
        fs::write(&new, b"new").unwrap();
        let old = replace_executable(&new, &current).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new");
        assert_eq!(fs::read(&old).unwrap(), b"old");
        fs::write(dir.path().join("ModUpdater.exe.123.old"), b"x").unwrap();
        fs::write(dir.path().join("other.old"), b"x").unwrap();
        assert_eq!(cleanup_old(&current), 2);
        assert!(dir.path().join("other.old").exists());
    }
}
