//! Наблюдение за игрой по её логу (часть `game_runner.py`) и история запусков (`launch_history.py`):
//! дошла ли игра до меню, вылетела ли, сколько грузилась, и после какой операции с модами начались вылеты.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Value};

use crate::stats::Run;
use crate::transaction::Stored;

/// Строки лога: игра дошла до главного меню
pub const MENU_MARKERS: [&str; 3] = ["Sound engine started", "Narrator library successfully loaded", "OpenAL initialized"];
/// Строки лога: запуск не удался (загрузчик или игра упали)
pub const CRASH_MARKERS: [&str; 17] = [
    "---- Minecraft Crash Report ----",
    "Minecraft has crashed",
    "Incompatible mods found",
    "Incompatible mod set",
    "Mod resolution failed",
    "FormattedException",
    "Exception in thread \"main\"",
    "Mixin apply failed",
    "Mixin transformation of",
    "Encountered an unexpected exception",
    "Failed to start the minecraft server",
    "Game crashed! Crash report saved to",
    "Mod loading has failed",
    "Missing or unsupported mandatory dependencies",
    "java.lang.OutOfMemoryError",
    "UnsupportedClassVersionError",
    "Unsupported class file major version",
];
pub const MAX_RUNS: usize = 50;

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn modified(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Текст файла, изменённого после since (последние 3 МБ).
fn read_since(path: &Path, since: f64) -> Option<String> {
    if !path.is_file() || modified(path) < since {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    const LIMIT: u64 = 3_000_000;
    if len > LIMIT {
        file.seek(SeekFrom::Start(len - LIMIT)).ok()?;
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunState {
    /// Игра начала писать новый лог
    pub log_seen: bool,
    pub reached_menu: bool,
    pub crashed: bool,
    pub crash_file: Option<PathBuf>,
    pub reason: String,
}

/// Сколько игра грузилась: от первой строки лога до главного меню. None — меню не было.
pub fn load_seconds_from_log(text: &str) -> Option<f64> {
    // «[19:49:29]» (Fabric, ваниль) или «[30янв.2026 19:49:29.978]» (Forge, NeoForge)
    let time = Regex::new(r"^\[(?:[^\]]*?\s)?(\d{1,2}):(\d{2}):(\d{2})(?:[.,](\d{1,3}))?\]").unwrap();
    let mut first: Option<f64> = None;
    for line in text.lines() {
        let Some(c) = time.captures(line) else { continue };
        let n = |i: usize| c.get(i).map(|m| m.as_str()).unwrap_or("0");
        let millis = format!("{:0<3}", n(4)).parse::<f64>().unwrap_or(0.0) / 1000.0;
        let moment = n(1).parse::<f64>().unwrap_or(0.0) * 3600.0 + n(2).parse::<f64>().unwrap_or(0.0) * 60.0 + n(3).parse::<f64>().unwrap_or(0.0) + millis;
        let start = *first.get_or_insert(moment);
        if MENU_MARKERS.iter().any(|m| line.contains(m)) {
            let seconds = (moment - start).rem_euclid(86400.0); // Через полночь время «перескакивает» на ноль
            return Some((seconds * 10.0).round() / 10.0);
        }
    }
    None
}

pub fn load_seconds(game_dir: &Path, since: f64) -> Option<f64> {
    read_since(&game_dir.join("logs").join("latest.log"), since - 1.0).and_then(|t| load_seconds_from_log(&t))
}

pub fn newest_crash_report(game_dir: &Path, since: f64) -> Option<PathBuf> {
    fs::read_dir(game_dir.join("crash-reports"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt") && modified(p) >= since)
        .max_by(|a, b| modified(a).total_cmp(&modified(b)))
}

/// Что известно о запуске, начатом в момент since (по latest.log и папке crash-reports).
pub fn run_state(game_dir: &Path, since: f64) -> RunState {
    let mut state = RunState::default();
    if let Some(report) = newest_crash_report(game_dir, since) {
        state.crashed = true;
        state.crash_file = Some(report);
        state.reason = tr!("создан краш-репорт").into();
    }
    let log = game_dir.join("logs").join("latest.log");
    if let Some(text) = read_since(&log, since - 1.0) {
        state.log_seen = true;
        state.reached_menu = MENU_MARKERS.iter().any(|m| text.contains(m));
        if let Some(marker) = CRASH_MARKERS.iter().find(|m| text.contains(*m)) {
            if !state.crashed {
                state.crashed = true;
                state.crash_file = Some(log);
                state.reason = tr!("в логе: «{0}»", marker);
            }
        }
    }
    state
}

/// Идёт ли игра этой сборки: первые включённые jar в mods открыты другой программой (Java).
pub fn game_running(mods_dir: &Path) -> bool {
    let Ok(read) = fs::read_dir(mods_dir) else { return false };
    read.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jar")))
        .take(3)
        .any(|p| crate::process::file_in_use(&p))
}

// --- История запусков (profile["launches"]) ---

/// Добавляет запуск в историю (храним последние MAX_RUNS) — тот же формат, что у Python-версии.
pub fn record(history: Option<&Value>, run: &Run) -> Value {
    let mut runs: Vec<Value> = history.and_then(Value::as_array).cloned().unwrap_or_default();
    runs.push(json!({"start": run.start, "menu": run.menu, "crashed": run.crashed, "load": run.load}));
    let skip = runs.len().saturating_sub(MAX_RUNS);
    Value::Array(runs.into_iter().skip(skip).collect())
}

fn operation_time(created: &str) -> Option<f64> {
    let naive = chrono::NaiveDateTime::parse_from_str(created.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?;
    naive.and_local_timezone(chrono::Local).single().map(|t| t.timestamp() as f64)
}

/// Операция с модами, после которой игра только вылетает: до неё был удачный запуск, после — одни вылеты.
/// transactions — новые первыми (как `transaction::list`).
pub fn suspect_operation<'a>(runs: &[Run], transactions: &'a [Stored]) -> Option<&'a Stored> {
    if !runs.last()?.crashed {
        return None;
    }
    let last_ok = runs.iter().rev().find(|r| r.ok())?; // Ни разу не запускалась удачно — сравнивать не с чем
    let after: Vec<&Run> = runs.iter().filter(|r| r.start > last_ok.start).collect();
    if after.is_empty() || !after.iter().all(|r| r.crashed || !r.menu) {
        return None;
    }
    let first_bad = after.iter().map(|r| r.start).fold(f64::INFINITY, f64::min);
    transactions.iter().find(|t| operation_time(&t.manifest.created).is_some_and(|c| last_ok.start < c && c <= first_bad))
}

/// «sodium-0.6, lithium-0.14 (+2)» — что поменяла операция.
pub fn changed_mods(stored: &Stored, limit: usize) -> String {
    let mut files: Vec<String> = stored.manifest.installed.clone();
    if files.is_empty() {
        files = stored.manifest.backed_up.iter().map(|b| b.name.clone()).collect();
    }
    let names: Vec<String> = files.iter().map(|n| n.strip_suffix(".jar").unwrap_or(n).to_string()).collect();
    let mut shown = names.iter().take(limit).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > limit {
        shown.push_str(&format!(" (+{})", names.len() - limit));
    }
    shown
}

/// PID процессов Java, запущенных для этой папки игры (по командной строке).
pub fn find_game_processes(game_dir: &Path) -> Vec<u32> {
    if !cfg!(windows) || game_dir.as_os_str().is_empty() {
        return Vec::new();
    }
    let script = "Get-CimInstance Win32_Process -Filter \"Name like 'java%'\" | \
        Where-Object { $_.CommandLine -like ('*' + $env:MU_GAME_DIR + '*') } | \
        Select-Object -ExpandProperty ProcessId | ConvertTo-Json -Compress";
    let mut command = std::process::Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]).env("MU_GAME_DIR", game_dir.as_os_str());
    crate::process::no_window(&mut command);
    let Ok(output) = command.output() else { return Vec::new() };
    match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(Value::Array(list)) => list.iter().filter_map(Value::as_u64).map(|p| p as u32).collect(),
        Ok(Value::Number(n)) => n.as_u64().map(|p| vec![p as u32]).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Закрывает игру этой сборки. Возвращает число завершённых процессов.
pub fn stop_game(game_dir: &Path) -> usize {
    let pids = find_game_processes(game_dir);
    for pid in &pids {
        let mut command = std::process::Command::new("taskkill");
        command.args(["/PID", &pid.to_string(), "/T", "/F"]);
        crate::process::no_window(&mut command);
        let _ = command.output();
    }
    if !pids.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(1500)); // Даём Windows освободить файлы модов
    }
    pids.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::Manifest;

    #[test]
    fn load_time_from_log() {
        let log = "[19:49:29] [main/INFO]: Loading Minecraft\n[19:49:40] [Render thread/INFO]: x\n[19:50:01.5] [Render thread/INFO]: Sound engine started\n";
        assert_eq!(load_seconds_from_log(log), Some(32.5));
        let forge = "[30янв.2026 23:59:50.000] [main/INFO]: start\n[31янв.2026 00:00:10.250] [Render/INFO]: OpenAL initialized\n";
        assert_eq!(load_seconds_from_log(forge), Some(20.3));
        assert_eq!(load_seconds_from_log("[10:00:00] nothing"), None);
    }

    #[test]
    fn state_from_files() {
        let dir = tempfile::tempdir().unwrap();
        let since = now() - 5.0;
        assert_eq!(run_state(dir.path(), since), RunState::default());
        fs::create_dir_all(dir.path().join("logs")).unwrap();
        fs::write(dir.path().join("logs/latest.log"), "[10:00:00] Sound engine started\n").unwrap();
        let st = run_state(dir.path(), since);
        assert!(st.log_seen && st.reached_menu && !st.crashed);
        fs::create_dir_all(dir.path().join("crash-reports")).unwrap();
        fs::write(dir.path().join("crash-reports/crash-1.txt"), "---- Minecraft Crash Report ----").unwrap();
        let st = run_state(dir.path(), since);
        assert!(st.crashed && st.crash_file.unwrap().ends_with("crash-1.txt"));
    }

    #[test]
    fn running_by_open_jar() {
        let dir = tempfile::tempdir().unwrap();
        let jar = dir.path().join("a.jar");
        fs::write(&jar, b"x").unwrap();
        assert!(!game_running(dir.path()));
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = fs::OpenOptions::new().read(true).share_mode(1).open(&jar).unwrap(); // Как Java: только чтение
            assert!(game_running(dir.path()));
        }
    }

    #[test]
    fn history_and_suspect() {
        let run = |start: f64, menu: bool, crashed: bool| Run { start, menu, crashed, load: None };
        let mut history = Value::Null;
        for i in 0..55 {
            history = record(Some(&history), &run(i as f64, true, false));
        }
        assert_eq!(history.as_array().unwrap().len(), MAX_RUNS);

        let created = chrono::Local::now();
        let t = created.timestamp() as f64;
        let op = Stored {
            dir: PathBuf::new(),
            manifest: Manifest { created: created.format("%Y-%m-%dT%H:%M:%S").to_string(), installed: vec!["sodium-0.6.jar".into()], ..Default::default() },
        };
        let ops = vec![op];
        let runs = vec![run(t - 100.0, true, false), run(t + 10.0, false, true), run(t + 20.0, false, true)];
        assert!(suspect_operation(&runs, &ops).is_some());
        assert_eq!(changed_mods(&ops[0], 4), "sodium-0.6");
        let fine = vec![run(t - 100.0, true, false), run(t + 10.0, true, false)];
        assert!(suspect_operation(&fine, &ops).is_none());
    }
}
