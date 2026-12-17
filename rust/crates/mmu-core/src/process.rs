//! Процессы и Корзина Windows (части `game_runner.processes_running` и `maintenance.to_recycle_bin`).

use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};

/// Без чёрного окна консоли (для служебных программ: tasklist, java -version, установщики).
pub fn no_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// Открыт ли файл другой программой (Java держит jar модов открытыми, пока идёт игра).
/// Файл не трогается: пробуем открыть его без совместного доступа.
pub fn file_in_use(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        match std::fs::OpenOptions::new().read(true).share_mode(0).open(path) {
            Ok(_) => false,
            Err(e) => e.raw_os_error() == Some(ERROR_SHARING_VIOLATION),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Запущена ли хоть одна программа из `names` (имена .exe в нижнем регистре). Не Windows — false.
pub fn processes_running(names: &[&str]) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let mut command = Command::new("tasklist");
    command.args(["/FO", "CSV", "/NH"]);
    no_window(&mut command);
    let Ok(output) = command.output() else { return false };
    let text = String::from_utf8_lossy(&output.stdout).to_lowercase();
    names.iter().any(|name| text.contains(&format!("\"{name}\"")))
}

/// Удаляет файл или папку в Корзину Windows (можно восстановить). Не Windows — удаляет насовсем.
pub fn to_recycle_bin(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ShFileOpStruct {
            hwnd: isize,
            func: u32,
            from: *const u16,
            to: *const u16,
            flags: u16,
            aborted: i32,
            name_mappings: *mut std::ffi::c_void,
            progress_title: *const u16,
        }
        #[link(name = "shell32")]
        extern "system" {
            fn SHFileOperationW(op: *mut ShFileOpStruct) -> i32;
        }
        use std::os::windows::ffi::OsStrExt;
        let absolute = std::path::absolute(path)?;
        // Список путей: каждый с нулём на конце и ещё один ноль в конце списка
        let mut from: Vec<u16> = absolute.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        const FO_DELETE: u32 = 3;
        const FLAGS: u16 = 0x0040 | 0x0010 | 0x0004 | 0x0400; // ALLOWUNDO | NOCONFIRMATION | SILENT | NOERRORUI
        let mut op = ShFileOpStruct {
            hwnd: 0,
            func: FO_DELETE,
            from: from.as_ptr(),
            to: std::ptr::null(),
            flags: FLAGS,
            aborted: 0,
            name_mappings: std::ptr::null_mut(),
            progress_title: std::ptr::null(),
        };
        // SAFETY: строка `from` живёт до конца вызова и оканчивается двумя нулями, как требует SHFileOperationW.
        let code = unsafe { SHFileOperationW(&mut op) };
        if code != 0 || op.aborted != 0 || path.exists() {
            bail!(
                "Не удалось удалить {} (код {code}) — возможно, файлы открыты в игре или лаунчере.",
                path.display()
            );
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_missing_is_ok() {
        assert!(to_recycle_bin(Path::new("C:/no/such/path/modupdater-test")).is_ok());
    }
}
