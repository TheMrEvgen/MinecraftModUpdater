//! Действия с файлами модов: выключить/включить, удалить (с бэкапом), иконки.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::jar::{enabled_name, is_disabled, DISABLED_SUFFIX};
use crate::transaction::Transaction;

/// Выключает (`*.disabled`) или включает файл. Возвращает новый путь.
pub fn set_disabled(path: &Path, disabled: bool) -> Result<PathBuf> {
    let name = path.file_name().context(tr!("путь без имени"))?.to_string_lossy().into_owned();
    if is_disabled(&name) == disabled {
        return Ok(path.to_path_buf());
    }
    let new_name = if disabled { format!("{name}{DISABLED_SUFFIX}") } else { enabled_name(&name).to_string() };
    let target = path.with_file_name(new_name);
    if target.exists() {
        bail!(tr!("файл {0} уже есть", target.display()));
    }
    fs::rename(path, &target).with_context(|| tr!("не переименовывается {0} — игра запущена?", name))?;
    Ok(target)
}

/// Убирает файлы в бэкап одной операцией «удаление» (её можно откатить).
/// Возвращает удалённые имена и ошибки.
pub fn remove(mods_dir: &Path, paths: &[PathBuf]) -> (Vec<String>, Vec<String>) {
    let mut tx = Transaction::new(mods_dir, "remove");
    let mut removed = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match tx.backup_file(path) {
            Ok(_) => removed.push(name),
            Err(e) => errors.push(format!("{name}: {e:#}")),
        }
    }
    (removed, errors)
}

/// Открывает папку в Проводнике, выделив файл.
pub fn show_in_explorer(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = open::that(path.parent().unwrap_or(path));
    }
}

/// Открывает ссылку или папку программой по умолчанию.
pub fn open(target: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", target])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

const ICON_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Иконка проекта: из кэша на диске или с сервера (с сохранением в кэш). Возвращает байты файла.
pub fn icon_bytes(agent: &ureq::Agent, cache_dir: &Path, project_id: &str, url: &str) -> Result<Vec<u8>> {
    let safe: String = project_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    let path = cache_dir.join(format!("{safe}.img"));
    if let Ok(bytes) = fs::read(&path) {
        if !bytes.is_empty() {
            return Ok(bytes);
        }
    }
    let response = agent.get(url).call().with_context(|| tr!("иконка {0}", url))?;
    let mut bytes = Vec::new();
    response.into_reader().take(ICON_MAX_BYTES).read_to_end(&mut bytes)?;
    fs::create_dir_all(cache_dir)?;
    fs::write(&path, &bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction;

    #[test]
    fn disable_enable_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path();
        let jar = mods.join("a.jar");
        fs::write(&jar, b"x").unwrap();
        let off = set_disabled(&jar, true).unwrap();
        assert_eq!(off.file_name().unwrap(), "a.jar.disabled");
        assert_eq!(set_disabled(&off, true).unwrap(), off);
        let on = set_disabled(&off, false).unwrap();
        assert_eq!(on, jar);

        let (removed, errors) = remove(mods, std::slice::from_ref(&jar));
        assert_eq!(removed, ["a.jar"]);
        assert!(errors.is_empty());
        assert!(!jar.exists());
        let stored = transaction::list(mods);
        assert_eq!(stored[0].manifest.kind, "remove");
        assert!(transaction::rollback(mods, &stored[0]).is_empty());
        assert!(jar.exists());
    }
}
