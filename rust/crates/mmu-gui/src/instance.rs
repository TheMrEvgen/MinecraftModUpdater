//! Одна копия программы (как `single_instance.py`): повторный запуск — двойной щелчок по .mrpack, ссылка
//! `modupdater://`, ярлык — передаёт аргументы уже открытому окну и завершается.
//!
//! Открытая копия слушает порт на 127.0.0.1; порт и случайный ключ лежат в `instance.json` в папке данных.
//! Сообщение без верного ключа отбрасывается.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mmu_core::config;
use serde_json::{json, Value};

/// Новая копия при перезапуске: дождаться закрытия старой, а не передавать ей аргументы
pub const RESTART_FLAG: &str = "--restarted";

fn info_path() -> PathBuf {
    config::data_dir().join("instance.json")
}

fn running() -> Option<(SocketAddr, String)> {
    let raw = std::fs::read(info_path()).ok()?;
    let info: Value = serde_json::from_slice(&raw).ok()?;
    let port = info.get("port")?.as_u64()? as u16;
    let token = info.get("token")?.as_str()?.to_string();
    Some((SocketAddr::from(([127, 0, 0, 1], port)), token))
}

/// Файлы сборок, папки и ссылки `modupdater://` из командной строки.
pub fn external_args(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|a| {
            let lower = a.to_lowercase();
            lower.starts_with("modupdater:") || lower.ends_with(".mrpack") || lower.ends_with(".zip") || (!a.starts_with("--") && PathBuf::from(a).is_dir())
        })
        .cloned()
        .collect()
}

/// True — программа уже открыта и получила аргументы.
pub fn send_to_running(args: &[String]) -> bool {
    let Some((addr, token)) = running() else { return false };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else { return false };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let message = json!({"token": token, "args": args}).to_string();
    if stream.write_all(format!("{message}\n").as_bytes()).is_err() {
        return false;
    }
    // Ответ «ok» — сообщение принято именно нашей программой (а не чужой, занявшей порт)
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).is_ok() && reply.trim() == "ok"
}

/// Ждёт, пока закроется прежняя копия (перезапуск, обновление). True — дождались.
pub fn wait_for_previous(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while let Some((addr, _)) = running() {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    true
}

/// Начинает принимать аргументы от следующих запусков.
pub fn serve(on_args: impl Fn(Vec<String>) + Send + 'static) {
    let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else { return };
    let Ok(addr) = listener.local_addr() else { return };
    let token: String = (0..4).map(|_| format!("{:08x}", random_u32())).collect();
    let path = info_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, json!({"port": addr.port(), "token": token, "pid": std::process::id()}).to_string());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if message.get("token").and_then(Value::as_str) != Some(token.as_str()) {
                continue;
            }
            let args: Vec<String> = message
                .get("args")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let _ = (&stream).write_all(b"ok\n");
            on_args(args);
        }
    });
}

/// Убирает отметку о себе при выходе (чужую — не трогает).
pub fn stop() {
    let path = info_path();
    let mine = std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.get("pid").and_then(Value::as_u64))
        == Some(std::process::id() as u64);
    if mine {
        let _ = std::fs::remove_file(path);
    }
}

fn random_u32() -> u32 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish() as u32
}

/// Параметры ссылки после «?»: (имя, значение).
pub type LinkParams = Vec<(String, String)>;

/// Ссылка `modupdater://действие/значение?параметры`: (действие, значение, параметры).
pub fn parse_link(link: &str) -> Option<(String, String, LinkParams)> {
    let rest = link.get(link.find(':')? + 1..)?.trim_start_matches('/');
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.trim_end_matches('/');
    let (action, value) = path.split_once('/').unwrap_or((path, ""));
    let params = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect();
    Some((action.to_lowercase(), percent_decode(value), params))
}

pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let (a, v, q) = parse_link("modupdater://mod/sodium").unwrap();
        assert_eq!((a.as_str(), v.as_str(), q.len()), ("mod", "sodium", 0));
        let (a, v, _) = parse_link("modupdater://profile/%D0%9C%D0%BE%D1%8F%20%D1%81%D0%B1%D0%BE%D1%80%D0%BA%D0%B0/").unwrap();
        assert_eq!((a.as_str(), v.as_str()), ("profile", "Моя сборка"));
        let (a, _, q) = parse_link("modupdater://mrpack?url=https%3A%2F%2Fx.org%2Fp.mrpack").unwrap();
        assert_eq!(a, "mrpack");
        assert_eq!(q, vec![("url".to_string(), "https://x.org/p.mrpack".to_string())]);
        let (a, v, _) = parse_link("modupdater:import/eJxLz").unwrap();
        assert_eq!((a.as_str(), v.as_str()), ("import", "eJxLz"));
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%2"), "a%2");
    }

    #[test]
    fn args_filter() {
        let args: Vec<String> = ["--restarted", "x.mrpack", "modupdater://mod/a", "C:\\нет\\такой"].iter().map(|s| s.to_string()).collect();
        assert_eq!(external_args(&args), ["x.mrpack", "modupdater://mod/a"]);
    }

    #[test]
    fn second_copy_hands_over_args() {
        let dir = std::env::temp_dir().join(format!("mmu-instance-{}", std::process::id()));
        std::env::set_var("MODUPDATER_ALPHA_DIR", &dir);
        assert!(!send_to_running(&["--activate".into()])); // Никто не слушает
        let (tx, rx) = std::sync::mpsc::channel();
        serve(move |args| tx.send(args).unwrap());
        assert!(send_to_running(&["modupdater://mod/sodium".into()]));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), ["modupdater://mod/sodium"]);
        // Чужой ключ — сообщение не принимается
        let (addr, _) = running().unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(b"{\"token\":\"bad\",\"args\":[\"x\"]}\n").unwrap();
        drop(stream);
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        stop();
        assert!(!info_path().exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
