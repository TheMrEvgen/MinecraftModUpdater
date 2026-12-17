//! Установленная программа (перенос `installer.py`): ярлыки, пункт в «Установке и удалении программ»,
//! открытие .mrpack двойным щелчком и ссылки `modupdater://`. Всё в профиле пользователя, без прав администратора.
//!
//! После перехода с Python-версии Rust-версия стоит на месте `ModUpdater.exe`, поэтому записи реестра те же:
//! «Удалить» в «Параметрах» Windows запускает её с `--uninstall`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config;

pub const APP_TITLE: &str = "Minecraft Mod Updater";
pub const EXE_NAME: &str = "ModUpdater.exe";
pub const UNINSTALL_KEY: &str = "MinecraftModUpdater";
pub const MRPACK_PROGID: &str = "MinecraftModUpdater.mrpack";
pub const PROTOCOL: &str = "modupdater";
/// Запуск свёрнутым в трей (автозапуск с Windows)
pub const TRAY_FLAG: &str = "--tray";

/// Пути установки. В тестах подменяются (registry_root — свой раздел реестра).
#[derive(Debug, Clone)]
pub struct InstallPaths {
    pub install_dir: PathBuf,
    pub start_menu_dir: PathBuf,
    pub desktop_dir: PathBuf,
    pub registry_root: String,
}

impl InstallPaths {
    pub fn exe(&self) -> PathBuf {
        self.install_dir.join(EXE_NAME)
    }
    pub fn start_shortcut(&self) -> PathBuf {
        self.start_menu_dir.join(format!("{APP_TITLE}.lnk"))
    }
    pub fn desktop_shortcut(&self) -> PathBuf {
        self.desktop_dir.join(format!("{APP_TITLE}.lnk"))
    }
    fn key(&self, which: &str) -> String {
        let root = &self.registry_root;
        match which {
            "uninstall" => format!("{root}\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{UNINSTALL_KEY}"),
            "mrpack_ext" => format!("{root}\\Classes\\.mrpack\\OpenWithProgids"),
            "mrpack_progid" => format!("{root}\\Classes\\{MRPACK_PROGID}"),
            "mrpack_default" => format!("{root}\\Classes\\.mrpack"),
            "protocol" => format!("{root}\\Classes\\{PROTOCOL}"),
            "run" => format!("{root}\\Microsoft\\Windows\\CurrentVersion\\Run"),
            _ => unreachable!(),
        }
    }
}

fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_paths() -> InstallPaths {
    InstallPaths {
        install_dir: env_dir("LOCALAPPDATA").join("Programs").join(APP_TITLE),
        start_menu_dir: env_dir("APPDATA").join("Microsoft").join("Windows").join("Start Menu").join("Programs"),
        desktop_dir: desktop_dir(),
        registry_root: "Software".into(),
    }
}

/// Рабочий стол (может быть перенесён в OneDrive — спрашиваем Windows).
pub fn desktop_dir() -> PathBuf {
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn SHGetFolderPathW(owner: isize, folder: i32, token: isize, flags: u32, path: *mut u16) -> i32;
        }
        let mut buf = [0u16; 260];
        // SAFETY: буфер на MAX_PATH символов, как требует функция
        if unsafe { SHGetFolderPathW(0, 0x0010, 0, 0, buf.as_mut_ptr()) } == 0 {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        }
    }
    env_dir("USERPROFILE").join("Desktop")
}

// --- Реестр (HKEY_CURRENT_USER) ---

#[cfg(windows)]
mod reg {
    use std::io;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }
    pub fn read(path: &str, name: &str) -> Option<String> {
        hkcu().open_subkey(path).ok()?.get_value::<String, _>(name).ok()
    }
    pub fn set(path: &str, name: &str, value: &str) -> io::Result<()> {
        hkcu().create_subkey(path)?.0.set_value(name, &value.to_string())
    }
    pub fn set_dword(path: &str, name: &str, value: u32) -> io::Result<()> {
        hkcu().create_subkey(path)?.0.set_value(name, &value)
    }
    pub fn delete_tree(path: &str) {
        let _ = hkcu().delete_subkey_all(path);
    }
    pub fn delete_value(path: &str, name: &str) {
        if let Ok(key) = hkcu().open_subkey_with_flags(path, KEY_SET_VALUE) {
            let _ = key.delete_value(name);
        }
    }
    pub fn notify_shell() {
        #[link(name = "shell32")]
        extern "system" {
            fn SHChangeNotify(event: i32, flags: u32, a: *const u8, b: *const u8);
        }
        // SAFETY: SHCNE_ASSOCCHANGED без параметров
        unsafe { SHChangeNotify(0x0800_0000, 0, std::ptr::null(), std::ptr::null()) };
    }
}

#[cfg(not(windows))]
mod reg {
    use std::io;
    pub fn read(_: &str, _: &str) -> Option<String> {
        None
    }
    pub fn set(_: &str, _: &str, _: &str) -> io::Result<()> {
        Err(io::Error::other(tr!("только Windows")))
    }
    pub fn set_dword(_: &str, _: &str, _: u32) -> io::Result<()> {
        Err(io::Error::other(tr!("только Windows")))
    }
    pub fn delete_tree(_: &str) {}
    pub fn delete_value(_: &str, _: &str) {}
    pub fn notify_shell() {}
}

// --- Состояние ---

#[derive(Debug, Clone)]
pub struct InstallState {
    pub installed: bool,
    pub installed_version: Option<String>,
    /// Запущена именно установленная копия
    pub running_installed: bool,
    pub exe: PathBuf,
    pub mrpack: bool,
    pub protocol: bool,
    pub desktop: bool,
    pub autostart: bool,
}

fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    norm(a) == norm(b)
}

pub fn state(paths: &InstallPaths) -> InstallState {
    let version = reg::read(&paths.key("uninstall"), "DisplayVersion");
    let exe = paths.exe();
    let current = std::env::current_exe().unwrap_or_default();
    InstallState {
        installed: exe.is_file() && version.is_some(),
        installed_version: version,
        running_installed: same_file(&current, &exe),
        mrpack: reg::read(&format!("{}\\shell\\open\\command", paths.key("mrpack_progid")), "").is_some(),
        protocol: reg::read(&format!("{}\\shell\\open\\command", paths.key("protocol")), "").is_some(),
        desktop: paths.desktop_shortcut().is_file(),
        autostart: reg::read(&paths.key("run"), UNINSTALL_KEY).is_some(),
        exe,
    }
}

/// Запущена установленная копия: в «Установке программ» — версия Rust-версии (после перехода там ещё Python-версия).
pub fn mark_running_version(paths: &InstallPaths) {
    let st = state(paths);
    if st.running_installed && st.installed_version.is_some() && st.installed_version.as_deref() != Some(crate::VERSION) {
        let _ = reg::set(&paths.key("uninstall"), "DisplayVersion", crate::VERSION);
    }
}

/// Запуск вместе с Windows — сразу в трей, без окна.
pub fn set_autostart(paths: &InstallPaths, enabled: bool, exe: &Path) -> std::io::Result<()> {
    if enabled {
        reg::set(&paths.key("run"), UNINSTALL_KEY, &format!("\"{}\" {TRAY_FLAG}", exe.display()))
    } else {
        reg::delete_value(&paths.key("run"), UNINSTALL_KEY);
        Ok(())
    }
}

/// Ярлык .lnk через WScript.Shell (стандартный компонент Windows).
pub fn create_shortcut(path: &Path, target: &Path) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let script = "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:MU_LNK); $s.TargetPath = $env:MU_TARGET; \
                  $s.WorkingDirectory = Split-Path $env:MU_TARGET; $s.IconLocation = \"$env:MU_TARGET,0\"; \
                  $s.Description = $env:MU_DESC; $s.Save()";
    let mut command = std::process::Command::new("powershell");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("MU_LNK", path)
        .env("MU_TARGET", target)
        .env("MU_DESC", APP_TITLE);
    crate::process::no_window(&mut command);
    let status = command.output()?.status;
    anyhow::ensure!(status.success(), tr!("ярлык {0} не создан", path.display()));
    Ok(())
}

/// Устанавливает (или обновляет) программу. Возвращает выполненные шаги для отчёта.
pub fn install(paths: &InstallPaths, source_exe: &Path, desktop: bool, associate_mrpack: bool, protocol: bool) -> anyhow::Result<Vec<String>> {
    let mut done = Vec::new();
    fs::create_dir_all(&paths.install_dir)?;
    let exe = paths.exe();
    if !same_file(source_exe, &exe) {
        fs::copy(source_exe, &exe)?;
        done.push(tr!("Программа скопирована в {0}", paths.install_dir.display()));
    }
    create_shortcut(&paths.start_shortcut(), &exe)?;
    done.push(tr!("Ярлык в меню «Пуск»").into());
    if desktop {
        create_shortcut(&paths.desktop_shortcut(), &exe)?;
        done.push(tr!("Ярлык на рабочем столе").into());
    } else {
        let _ = fs::remove_file(paths.desktop_shortcut());
    }
    let key = paths.key("uninstall");
    let exe_text = exe.display().to_string();
    let size_kb = fs::metadata(&exe).map(|m| (m.len() / 1024).max(1)).unwrap_or(1) as u32;
    for (name, value) in [
        ("DisplayName", APP_TITLE.to_string()),
        ("DisplayVersion", crate::VERSION.to_string()),
        ("Publisher", "TheMrEvgen".to_string()),
        ("DisplayIcon", format!("{exe_text},0")),
        ("InstallLocation", paths.install_dir.display().to_string()),
        ("UninstallString", format!("\"{exe_text}\" --uninstall")),
        ("QuietUninstallString", format!("\"{exe_text}\" --uninstall --quiet")),
    ] {
        reg::set(&key, name, &value)?;
    }
    reg::set_dword(&key, "NoModify", 1)?;
    reg::set_dword(&key, "NoRepair", 1)?;
    reg::set_dword(&key, "EstimatedSize", size_kb)?;
    done.push(tr!("Пункт в «Установке и удалении программ»").into());
    let open = format!("\"{exe_text}\" \"%1\"");
    if associate_mrpack {
        let progid = paths.key("mrpack_progid");
        reg::set(&progid, "", tr!("Сборка Modrinth (.mrpack)"))?;
        reg::set(&format!("{progid}\\DefaultIcon"), "", &format!("{exe_text},0"))?;
        reg::set(&format!("{progid}\\shell\\open\\command"), "", &open)?;
        reg::set(&paths.key("mrpack_ext"), MRPACK_PROGID, "")?;
        if reg::read(&paths.key("mrpack_default"), "").is_none_or(|v| v.is_empty()) {
            reg::set(&paths.key("mrpack_default"), "", MRPACK_PROGID)?; // Чужое значение по умолчанию не трогаем
        }
        done.push(tr!("Открытие .mrpack двойным щелчком").into());
    } else {
        reg::delete_tree(&paths.key("mrpack_progid"));
    }
    if protocol {
        let key = paths.key("protocol");
        reg::set(&key, "", "URL:Minecraft Mod Updater")?;
        reg::set(&key, "URL Protocol", "")?;
        reg::set(&format!("{key}\\DefaultIcon"), "", &format!("{exe_text},0"))?;
        reg::set(&format!("{key}\\shell\\open\\command"), "", &open)?;
        done.push(tr!("Ссылки modupdater://").into());
    } else {
        reg::delete_tree(&paths.key("protocol"));
    }
    reg::notify_shell();
    Ok(done)
}

/// Удаляет ярлыки, записи реестра и (после выхода программы) папку установки. Моды и сборки не затрагиваются.
pub fn uninstall(paths: &InstallPaths, remove_data: bool, schedule_exe_removal: bool) -> Vec<String> {
    let mut done = Vec::new();
    for shortcut in [paths.start_shortcut(), paths.desktop_shortcut()] {
        if shortcut.exists() && fs::remove_file(&shortcut).is_ok() {
            done.push(tr!("Удалён ярлык {0}", shortcut.file_name().unwrap_or_default().to_string_lossy()));
        }
    }
    if reg::read(&paths.key("mrpack_default"), "").as_deref() == Some(MRPACK_PROGID) {
        reg::delete_value(&paths.key("mrpack_default"), ""); // Снимаем только своё значение по умолчанию
    }
    for key in ["mrpack_progid", "protocol", "uninstall"] {
        reg::delete_tree(&paths.key(key));
    }
    reg::delete_value(&paths.key("mrpack_ext"), MRPACK_PROGID);
    reg::delete_value(&paths.key("run"), UNINSTALL_KEY);
    done.push(tr!("Записи реестра удалены").into());
    reg::notify_shell();
    if remove_data {
        let _ = fs::remove_dir_all(config::data_dir());
        // Папка Python-версии (в ней и alpha) — только для настоящей папки данных, не песочницы
        if std::env::var_os("MODUPDATER_ALPHA_DIR").is_none() {
            if let Some(dir) = config::python_data_dir() {
                let _ = fs::remove_dir_all(dir);
            }
        }
        done.push(tr!("Настройки и кэш удалены").into());
    }
    if schedule_exe_removal && paths.install_dir.is_dir() {
        // Запущенный .exe нельзя удалить сразу — удаляем папку через пару секунд после выхода
        let mut command = std::process::Command::new("cmd");
        command.arg("/c").arg(format!("ping 127.0.0.1 -n 3 >nul & rmdir /s /q \"{}\"", paths.install_dir.display()));
        crate::process::no_window(&mut command);
        if command.spawn().is_ok() {
            done.push(tr!("Папка программы будет удалена после выхода").into());
        }
    }
    done
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn install_and_uninstall_in_test_registry() {
        let dir = tempfile::tempdir().unwrap();
        let root = format!("Software\\MMU-test-{}", std::process::id());
        let paths = InstallPaths {
            install_dir: dir.path().join("app"),
            start_menu_dir: dir.path().join("start"),
            desktop_dir: dir.path().join("desktop"),
            registry_root: root.clone(),
        };
        let source = dir.path().join("src.exe");
        fs::write(&source, b"exe").unwrap();
        // Ярлыки — через PowerShell; здесь проверяем реестр, поэтому ярлыки создаём заранее как файлы
        fs::create_dir_all(&paths.start_menu_dir).unwrap();
        fs::create_dir_all(&paths.desktop_dir).unwrap();
        let done = install(&paths, &source, true, true, true);
        if let Err(e) = &done {
            // Без PowerShell (урезанная система) — проверяем хотя бы удаление
            eprintln!("install: {e:#}");
        }
        set_autostart(&paths, true, &paths.exe()).unwrap();
        let st = state(&paths);
        if done.is_ok() {
            assert!(st.installed && st.mrpack && st.protocol && st.desktop);
            assert_eq!(st.installed_version.as_deref(), Some(crate::VERSION));
        }
        assert!(st.autostart);
        uninstall(&paths, false, false);
        let st = state(&paths);
        assert!(!st.mrpack && !st.protocol && !st.autostart && st.installed_version.is_none());
        assert!(!paths.start_shortcut().exists() && !paths.desktop_shortcut().exists());
        reg::delete_tree(&root);
    }
}
