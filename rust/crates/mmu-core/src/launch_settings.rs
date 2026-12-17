//! Java и память сборки в настройках её лаунчера (`java_check.py`): что выставлено в Prism Launcher / MultiMC
//! (instance.cfg и общий .cfg) и в установке Minecraft Launcher, что из этого помешает запуску и как это исправить
//! прямо в лаунчере — с копией файла для отмены.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use regex::Regex;
use serde_json::Value;

use crate::config::Profile;
use crate::java::{java_major, java_version_of, recommended_memory, required_java, total_memory_mb};
use crate::launch::instance_dir;
use crate::official;

pub const INSTANCE_CFG: &str = "instance.cfg";
/// Аргументы официального лаунчера по умолчанию (с них начинается javaArgs, если своих не было)
pub const OFFICIAL_JAVA_ARGS: &str = "-Xmx{0}G -XX:+UnlockExperimentalVMOptions -XX:+UseG1GC -XX:G1NewSizePercent=20 \
-XX:G1ReservePercent=20 -XX:MaxGCPauseMillis=50 -XX:G1HeapRegionSize=32M";
/// Столько оставляем Windows и остальным программам, ГБ
pub const SYSTEM_RESERVE_GB: u64 = 3;

/// Где программа умеет менять память.
pub fn memory_fixable(source: &str) -> bool {
    matches!(source, "prism" | "multimc" | "official")
}

/// Где программа умеет отдать выбор Java лаунчеру.
pub fn java_fixable(source: &str) -> bool {
    matches!(source, "prism" | "official")
}

/// Память по умолчанию, если в настройках её нет: Prism — 4 ГБ, MultiMC — 1 ГБ, официальный лаунчер — 2 ГБ.
fn default_memory(launcher: &str) -> u64 {
    match launcher {
        "prism" => 4096,
        "multimc" => 1024,
        _ => 2048,
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    /// prism / multimc / official
    pub launcher: String,
    /// Выделено игре (-Xmx), МБ
    pub memory_mb: Option<u64>,
    /// Версия Java, на которой лаунчер запустит игру (если известна)
    pub java: Option<u32>,
    /// Лаунчер сам подбирает Java под версию игры
    pub java_auto: bool,
    /// instance / global (Prism, MultiMC) или minecraft (папка .minecraft)
    pub paths: HashMap<&'static str, PathBuf>,
}

pub fn read_cfg(path: &Path) -> HashMap<String, String> {
    let text = fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    text.lines()
        .filter(|l| l.contains('=') && !l.starts_with(['[', ';', '#']))
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect()
}

fn is_true(value: Option<&String>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// -Xmx из аргументов Java, МБ.
pub fn parse_xmx(args: &str) -> Option<u64> {
    let c = Regex::new(r"-Xmx(\d+)([kKmMgG]?)").unwrap().captures(args)?;
    let value: u64 = c[1].parse().ok()?;
    Some(match c[2].to_ascii_lowercase().as_str() {
        "g" => value * 1024,
        "m" => value,
        "k" => value / 1024,
        _ => value / (1024 * 1024),
    })
}

/// «4 ГБ», «1,5 ГБ».
pub fn format_gb(mb: u64) -> String {
    let gb = mb as f64 / 1024.0;
    let text = if (gb - gb.round()).abs() < 0.05 { format!("{}", gb.round() as u64) } else { format!("{gb:.1}") };
    let text = if crate::i18n::language() == crate::i18n::DEFAULT_LANGUAGE { text.replace('.', ",") } else { text };
    tr!("{0} ГБ", text)
}

/// (instance.cfg, общий prismlauncher.cfg / multimc.cfg).
fn prism_paths(game_dir: &Path, launcher: &str) -> (PathBuf, PathBuf) {
    let inst = instance_dir(game_dir);
    let name = if launcher == "prism" { "prismlauncher.cfg" } else { "multimc.cfg" };
    let mut candidates: Vec<PathBuf> = inst.parent().and_then(Path::parent).map(|root| root.join(name)).into_iter().collect();
    if launcher == "prism" {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            candidates.push(PathBuf::from(appdata).join("PrismLauncher").join(name));
        }
    }
    let global = candidates.iter().find(|c| c.is_file()).cloned().or_else(|| candidates.first().cloned()).unwrap_or_default();
    (inst.join(INSTANCE_CFG), global)
}

fn official_installation(profile: &Profile) -> (PathBuf, Option<Value>) {
    let mc_dir = official::minecraft_dir();
    let key = profile.extra.get("launcher_id").and_then(Value::as_str).unwrap_or_default();
    let item = official::read_profiles(&mc_dir).ok().and_then(|d| d["profiles"].get(key).cloned()).filter(Value::is_object);
    (mc_dir, item)
}

/// Память и Java сборки по настройкам её лаунчера. None — лаунчер не поддерживается или настройки не найдены.
pub fn read_settings(profile: &Profile) -> Option<Settings> {
    let launcher = profile.source.as_str();
    let game_dir = profile.game_dir();
    if matches!(launcher, "prism" | "multimc") && !profile.mods_path.is_empty() {
        let (inst_path, global_path) = prism_paths(&game_dir, launcher);
        if !inst_path.is_file() {
            return None;
        }
        let (inst, global) = (read_cfg(&inst_path), read_cfg(&global_path));
        let mut settings = Settings { launcher: launcher.into(), ..Settings::default() };
        settings.paths.insert("instance", inst_path);
        settings.paths.insert("global", global_path);
        let memory = if is_true(inst.get("OverrideMemory")) { inst.get("MaxMemAlloc") } else { global.get("MaxMemAlloc") };
        settings.memory_mb = Some(memory.and_then(|m| m.parse().ok()).unwrap_or(default_memory(launcher)));
        let global_auto = launcher == "prism" && is_true(global.get("AutomaticJavaSwitch"));
        let java_of = |cfg: &HashMap<String, String>| {
            cfg.get("JavaVersion").and_then(|v| java_major(v)).or_else(|| cfg.get("JavaPath").filter(|p| !p.is_empty()).and_then(|p| java_version_of(Path::new(p))))
        };
        if is_true(inst.get("OverrideJavaLocation")) {
            // Своя Java сборки: выбрана вручную или запомнена Prism при прошлом автовыборе — проверяем в обоих случаях
            settings.java = java_of(&inst);
        } else {
            settings.java_auto = global_auto;
            settings.java = java_of(&global);
        }
        return Some(settings);
    }
    if launcher == "official" && profile.extra.get("launcher_id").and_then(Value::as_str).is_some() {
        let (mc_dir, item) = official_installation(profile);
        let item = item?;
        let mut settings = Settings { launcher: launcher.into(), ..Settings::default() };
        settings.paths.insert("minecraft", mc_dir);
        settings.memory_mb = Some(item["javaArgs"].as_str().and_then(parse_xmx).unwrap_or(default_memory(launcher)));
        match item["javaDir"].as_str().filter(|d| !d.is_empty()) {
            Some(dir) => settings.java = java_version_of(Path::new(dir)),
            None => settings.java_auto = true, // Своя Java лаунчера под каждую версию игры
        }
        return Some(settings);
    }
    None
}

/// Что помешает запуску.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    /// "java" | "memory" | "memory_high"
    pub kind: &'static str,
    pub text: String,
    /// Подпись кнопки исправления; пусто — исправить можно только вручную
    pub fix: String,
    /// Для памяти — сколько выставить, МБ
    pub value: u64,
}

/// Не та Java, мало памяти для стольких модов, памяти больше, чем есть в компьютере.
pub fn check(profile: &Profile, mod_count: usize, settings: Option<Settings>, total_mb: Option<u64>) -> Vec<Issue> {
    let Some(settings) = settings.or_else(|| read_settings(profile)) else { return Vec::new() };
    let mut issues = Vec::new();
    if let (Some((low, high)), Some(java)) = (required_java(&profile.game_version, Some(profile.loader.as_str())), settings.java) {
        if !settings.java_auto && (java < low || high.is_some_and(|h| java > h)) {
            let wanted = if high == Some(low) { tr!("Java {0}", low) } else { tr!("Java {0} или новее", low) };
            let text = tr!("Minecraft {0} нужна {1}, а лаунчер запустит игру на Java {2}.", profile.game_version, wanted, java);
            let fix = if java_fixable(&settings.launcher) { tr!("Выбирать Java автоматически").to_string() } else { String::new() };
            issues.push(Issue { kind: "java", text, fix, value: 0 });
        }
    }
    if let Some(memory) = settings.memory_mb {
        let want = recommended_memory(mod_count, total_mb);
        if total_mb.is_some_and(|total| memory > total.saturating_sub(2048)) {
            issues.push(Issue {
                kind: "memory_high",
                text: tr!(
                    "Игре выделено {0}, а в компьютере всего {1} — Windows начнёт тормозить или игра не запустится.",
                    format_gb(memory),
                    format_gb(total_mb.unwrap_or_default())
                ),
                fix: tr!("Выставить {0}", format_gb(want)),
                value: want,
            });
        } else if memory + 1024 < want {
            issues.push(Issue {
                kind: "memory",
                text: tr!("Игре выделено {0} — для {1} модов этого мало, лучше {2}.", format_gb(memory), mod_count, format_gb(want)),
                fix: tr!("Выставить {0}", format_gb(want)),
                value: want,
            });
        }
    }
    issues
}

/// То же с объёмом памяти этого компьютера.
pub fn check_here(profile: &Profile, mod_count: usize) -> Vec<Issue> {
    check(profile, mod_count, None, total_memory_mb())
}

/// Сколько выставить по кнопке «не хватило памяти» в разборе вылета: по рекомендации, а если и так столько —
/// ещё 2 ГБ. Err — больше выделить нельзя (текст для человека).
pub fn memory_after_crash(profile: &Profile, mod_count: usize) -> std::result::Result<u64, String> {
    let total = total_memory_mb();
    let mut want = recommended_memory(mod_count, total);
    if let Some(current) = read_settings(profile).and_then(|s| s.memory_mb).filter(|m| *m >= want) {
        want = current + 2048;
        if let Some(total) = total.filter(|t| want > t.saturating_sub(SYSTEM_RESERVE_GB * 1024)) {
            return Err(tr!(
                "Игре уже выделено {0} из {1}. Больше выделить нельзя — уберите тяжёлые моды или шейдеры.",
                format_gb(current),
                format_gb(total)
            ));
        }
    }
    Ok(want)
}

/// Меняет ключи instance.cfg (None — удалить), остальное не трогает. Возвращает путь копии файла.
pub fn set_cfg(path: &Path, values: &[(&str, Option<String>)]) -> Result<PathBuf> {
    let copy = crate::launcher::backup(path)?;
    let text = String::from_utf8_lossy(&fs::read(path)?).into_owned();
    let mut left: Vec<(&str, Option<String>)> = values.to_vec();
    let mut result: Vec<String> = Vec::new();
    for line in text.lines() {
        let key = (line.contains('=') && !line.starts_with('[')).then(|| line.split('=').next().unwrap_or_default().trim());
        if let Some(i) = key.and_then(|k| left.iter().position(|(name, _)| *name == k)) {
            let (name, value) = left.remove(i);
            if let Some(value) = value {
                result.push(format!("{name}={value}"));
            }
            continue;
        }
        result.push(line.to_string());
    }
    let additions: Vec<String> = left.iter().filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}"))).collect();
    if !additions.is_empty() {
        // Новые ключи — в конец секции [General]
        let end = match result.iter().position(|l| l == "[General]") {
            Some(start) => (start + 1..result.len()).find(|&i| result[i].starts_with('[')).unwrap_or(result.len()),
            None => result.len(),
        };
        result.splice(end..end, additions);
    }
    let tmp = path.with_extension("cfg.tmp");
    fs::write(&tmp, result.join("\n") + "\n")?;
    fs::rename(&tmp, path)?;
    Ok(copy)
}

fn update_official(profile: &Profile, change: impl FnOnce(&mut Value)) -> Result<(PathBuf, PathBuf)> {
    let mc_dir = official::minecraft_dir();
    let mut data = official::read_profiles(&mc_dir)?;
    let key = profile.extra.get("launcher_id").and_then(Value::as_str).unwrap_or_default();
    let Some(item) = data["profiles"].get_mut(key).filter(|p| p.is_object()) else {
        bail!(tr!("Установка не найдена в Minecraft Launcher — возможно, её удалили."));
    };
    change(item);
    let copy = official::write(&mc_dir, &data)?;
    Ok((official::profiles_path(&mc_dir), copy))
}

/// Выделяет игре `memory_mb` в настройках лаунчера. Возвращает (файл, копия) для отмены.
pub fn set_memory(profile: &Profile, memory_mb: u64) -> Result<(PathBuf, PathBuf)> {
    let Some(settings) = read_settings(profile).filter(|s| memory_fixable(&s.launcher)) else {
        bail!(tr!("Память этой сборки меняется только в её лаунчере."));
    };
    if settings.launcher == "official" {
        let gb = (memory_mb as f64 / 1024.0).round().max(1.0) as u64;
        return update_official(profile, |item| {
            let args = item["javaArgs"].as_str().unwrap_or_default().to_string();
            item["javaArgs"] = if parse_xmx(&args).is_some() {
                Regex::new(r"-Xmx\d+[kKmMgG]?").unwrap().replace(&args, format!("-Xmx{gb}G").as_str()).into_owned()
            } else if !args.is_empty() {
                format!("-Xmx{gb}G {args}")
            } else {
                OFFICIAL_JAVA_ARGS.replace("{0}", &gb.to_string())
            }
            .into();
        });
    }
    let path = settings.paths["instance"].clone();
    let inst = read_cfg(&path);
    let minimum = if is_true(inst.get("OverrideMemory")) { inst.get("MinMemAlloc").and_then(|m| m.parse::<u64>().ok()) } else { None };
    let values = [
        ("OverrideMemory", Some("true".to_string())),
        ("MaxMemAlloc", Some(memory_mb.to_string())),
        ("MinMemAlloc", Some(minimum.unwrap_or(512).min(memory_mb).to_string())),
    ];
    let copy = set_cfg(&path, &values)?;
    Ok((path, copy))
}

/// Отдаёт выбор Java лаунчеру: Prism подберёт подходящую (или скачает), официальный возьмёт свою.
pub fn reset_java(profile: &Profile) -> Result<(PathBuf, PathBuf)> {
    let Some(settings) = read_settings(profile).filter(|s| java_fixable(&s.launcher)) else {
        bail!(tr!("Java этой сборки меняется только в её лаунчере."));
    };
    if settings.launcher == "official" {
        return update_official(profile, |item| {
            if let Some(map) = item.as_object_mut() {
                map.remove("javaDir");
            }
        });
    }
    if !is_true(read_cfg(&settings.paths["global"]).get("AutomaticJavaSwitch")) {
        bail!(tr!("В Prism выключен автоматический выбор Java: Настройки → Java → «Автоматически переключаться на подходящую Java»."));
    }
    let path = settings.paths["instance"].clone();
    let copy = set_cfg(&path, &[("OverrideJavaLocation", Some("false".into())), ("AutomaticJava", None), ("JavaPath", None), ("JavaVersion", None)])?;
    Ok((path, copy))
}

/// Вернуть файл из копии.
pub fn restore(path: &Path, copy: &Path) -> Result<()> {
    fs::copy(copy, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prism(dir: &Path, inst: &str, global: &str) -> Profile {
        let game = dir.join("instances").join("Pack").join("minecraft");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.parent().unwrap().join(INSTANCE_CFG), inst).unwrap();
        fs::write(dir.join("prismlauncher.cfg"), global).unwrap();
        Profile { mods_path: game.display().to_string(), source: "prism".into(), game_version: "1.21.1".into(), ..Profile::default() }
    }

    #[test]
    fn xmx_and_gb() {
        assert_eq!(parse_xmx("-Xms1G -Xmx6G -XX:+UseG1GC"), Some(6144));
        assert_eq!(parse_xmx("-Xmx2048m"), Some(2048));
        assert_eq!(parse_xmx("-XX:+UseG1GC"), None);
        assert_eq!(format_gb(4096), "4 ГБ");
        assert_eq!(format_gb(1536), "1,5 ГБ");
    }

    #[test]
    fn prism_memory_and_java() {
        let dir = tempfile::tempdir().unwrap();
        let profile = prism(dir.path(), "[General]\nname=Pack\nOverrideMemory=true\nMaxMemAlloc=2048\nOverrideJavaLocation=true\nJavaVersion=17.0.9\n", "AutomaticJavaSwitch=true\n");
        let settings = read_settings(&profile).unwrap();
        assert_eq!((settings.memory_mb, settings.java, settings.java_auto), (Some(2048), Some(17), false));
        let issues = check(&profile, 150, Some(settings), Some(32768));
        assert_eq!(issues.iter().map(|i| i.kind).collect::<Vec<_>>(), ["java", "memory"]);
        assert_eq!(issues[1].value, 5120);

        let (path, copy) = set_memory(&profile, 6144).unwrap();
        let cfg = read_cfg(&path);
        assert_eq!((cfg["MaxMemAlloc"].as_str(), cfg["MinMemAlloc"].as_str(), cfg["name"].as_str()), ("6144", "512", "Pack"));
        let (_, java_copy) = reset_java(&profile).unwrap();
        let cfg = read_cfg(&path);
        assert_eq!(cfg["OverrideJavaLocation"], "false");
        assert!(!cfg.contains_key("JavaVersion"));
        restore(&path, &java_copy).unwrap();
        restore(&path, &copy).unwrap();
        assert_eq!(read_cfg(&path)["MaxMemAlloc"], "2048");
    }

    #[test]
    fn new_keys_go_to_general_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(INSTANCE_CFG);
        fs::write(&path, "[General]\nname=Pack\n[UI]\nx=1\n").unwrap();
        set_cfg(&path, &[("MaxMemAlloc", Some("4096".into()))]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "[General]\nname=Pack\nMaxMemAlloc=4096\n[UI]\nx=1\n");
    }

    #[test]
    fn java_reset_needs_prism_auto_switch() {
        let dir = tempfile::tempdir().unwrap();
        let profile = prism(dir.path(), "OverrideJavaLocation=true\nJavaVersion=8\n", "AutomaticJavaSwitch=false\n");
        assert!(reset_java(&profile).is_err());
    }
}
