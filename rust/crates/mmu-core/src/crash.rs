//! Разбор краш-репорта или лога игры (перенос `crash_analysis.py`): какие моды упоминаются в ошибке и
//! не вылет ли это из-за Java, памяти или старого загрузчика (тогда искать виноватый мод бесполезно).
//!
//! Счёт подозрения складывается из упоминаний id мода, slug и названия: в разделе «Suspected Mods» — сильнее
//! всего, в строках исключений и Mixin — сильнее, в кадрах стека — слабее.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::jar;
use crate::model::ModEntry;

/// Слова, которые встречаются в логах всегда и ничего не говорят о виновнике
const IGNORED: [&str; 20] = [
    "minecraft", "fabric", "fabricloader", "forge", "neoforge", "quilt", "java", "mixin", "mixins", "api", "lib", "core",
    "common", "client", "server", "mod", "mods", "the", "and", "for",
];
const MIN_TOKEN: usize = 4;
/// Номер формата class-файла → версия Java: 52 — Java 8, 65 — Java 21
const CLASS_VERSION_BASE: i64 = 44;
const MEMORY_MARKERS: [&str; 4] = [
    "java.lang.OutOfMemoryError",
    "Description: Out of memory",
    "GC overhead limit exceeded",
    "Could not reserve enough space for object heap",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Suspect {
    /// Номер записи в переданном списке модов
    pub index: usize,
    pub score: u32,
    pub reasons: Vec<String>,
}

/// Вылет не из-за мода.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnosis {
    /// "java" — не та Java, "memory" — не хватило памяти, "loader" — старый загрузчик
    pub kind: String,
    pub text: String,
    /// Для "java": какая Java нужна (0 — неизвестно)
    pub java: i64,
    /// Для "loader": какая версия загрузчика нужна
    pub version: String,
}

#[derive(Debug, Clone, Default)]
pub struct CrashReport {
    pub path: PathBuf,
    pub summary: Vec<String>,
    pub suspects: Vec<Suspect>,
    pub diagnosis: Vec<Diagnosis>,
}

fn version_key(version: &str) -> Vec<u64> {
    Regex::new(r"\d+").unwrap().find_iter(version).take(4).filter_map(|m| m.as_str().parse().ok()).collect()
}

fn loader_title(id: &str) -> &str {
    match id {
        "fabricloader" => "Fabric Loader",
        "quilt_loader" => "Quilt Loader",
        "neoforge" => "NeoForge",
        "forge" => "Forge",
        other => other,
    }
}

/// Модам нужен загрузчик новее установленного — обновить надо его, а не выключать моды.
fn old_loader(text: &str) -> Option<Diagnosis> {
    let fabric = Regex::new(
        r"(?m)requires (?:version )?([\w.+-]+?) or later of (?:mod )?'([^']+)' \((fabricloader|quilt_loader)\), but only the wrong version is present: ([\w.+-]+?)!?$",
    )
    .unwrap();
    let requester =
        Regex::new(r"Mod '([^']+)' \([^)]*\) [\w.+-]+ requires (?:version )?[\w.+-]+ or later of (?:mod )?'[^']+' \((?:fabricloader|quilt_loader)\)")
            .unwrap();
    let forge = Regex::new(
        r"Mod ID: '(neoforge|forge)', Requested by: '([^']+)', Expected range: '[\[(]([^,\])']+)[^']*', Actual version: '([^']+)'",
    )
    .unwrap();
    let mut found: Vec<(String, String, String)> =
        fabric.captures_iter(text).map(|c| (c[1].to_string(), c[3].to_string(), c[4].to_string())).collect();
    let mut mods: Vec<String> = Vec::new();
    for c in requester.captures_iter(text) {
        if !mods.contains(&c[1].to_string()) {
            mods.push(c[1].to_string());
        }
    }
    for c in forge.captures_iter(text) {
        found.push((c[3].trim().to_string(), c[1].to_string(), c[4].to_string()));
        if !mods.contains(&c[2].to_string()) {
            mods.push(c[2].to_string());
        }
    }
    let (need, loader, have) = found.into_iter().max_by_key(|(need, _, _)| version_key(need))?;
    let who = if mods.is_empty() { String::new() } else { tr!(" (нужен для: {0})", mods.join(", ").chars().take(200).collect::<String>()) };
    Some(Diagnosis {
        kind: "loader".into(),
        text: tr!("Модам нужен {0} {1} или новее, а установлен {2}{3}.", loader_title(&loader), need, have, who),
        java: 0,
        version: need,
    })
}

/// Вылеты не из-за мода: не та Java, нехватка памяти, старый загрузчик.
pub fn diagnose(text: &str) -> Vec<Diagnosis> {
    let mut out = Vec::new();
    let too_old = Regex::new(
        r"class file version (\d+)(?:\.\d+)?\), this version of the Java Runtime only recognizes class file versions up to (\d+)",
    )
    .unwrap();
    let java = |text: String, need: i64| Diagnosis { kind: "java".into(), text, java: need, version: String::new() };
    if let Some(c) = too_old.captures(text) {
        let need = c[1].parse::<i64>().unwrap_or(0) - CLASS_VERSION_BASE;
        let have = c[2].parse::<i64>().unwrap_or(0) - CLASS_VERSION_BASE;
        out.push(java(tr!("Игре или моду нужна Java {0}, а запущена Java {1}.", need, have), need));
    } else if text.contains("UnsupportedClassVersionError") {
        out.push(java(tr!("Игре или моду нужна более новая Java, чем та, на которой её запустили.").into(), 0));
    }
    if out.is_empty() {
        if let Some(c) = Regex::new(r"Unsupported class file major version (\d+)").unwrap().captures(text) {
            let have = c[1].parse::<i64>().unwrap_or(0) - CLASS_VERSION_BASE;
            out.push(java(tr!("Загрузчик сборки не работает на Java {0} — нужна более старая Java.", have), 0));
        }
    }
    if let Some(loader) = old_loader(text) {
        out.push(loader);
    }
    if MEMORY_MARKERS.iter().any(|m| text.contains(m)) {
        out.push(Diagnosis {
            kind: "memory".into(),
            text: tr!("Игре не хватило памяти — выделите ей больше в лаунчере.").into(),
            java: 0,
            version: String::new(),
        });
    }
    out
}

/// Краш-репорты (новые первыми) и latest.log.
pub fn find_crash_files(game_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(game_dir.join("crash-reports"))
        .map(|r| {
            r.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "txt"))
                .map(|p| (fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out: Vec<PathBuf> = files.into_iter().map(|(_, p)| p).collect();
    let latest = game_dir.join("logs").join("latest.log");
    if latest.is_file() {
        out.push(latest);
    }
    out
}

fn clean(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).collect()
}

fn tokens(entry: &ModEntry) -> HashSet<String> {
    let mut out: HashSet<String> = entry.mod_ids.iter().map(|i| i.to_lowercase()).collect();
    if let Some(slug) = &entry.slug {
        out.insert(slug.to_lowercase());
    }
    let name = clean(&entry.name.to_lowercase());
    if !name.is_empty() {
        out.insert(name);
    }
    if entry.has_file() {
        let lower = jar::enabled_name(&entry.file_name).to_lowercase();
        let split = Regex::new(r"[-_+ ]\d").unwrap();
        let stem = split.find(&lower).map(|m| &lower[..m.start()]).unwrap_or(&lower);
        out.insert(clean(stem));
    }
    out.retain(|t| t.len() >= MIN_TOKEN && !IGNORED.contains(&t.as_str()));
    out
}

/// Есть ли token в строке отдельным словом (не частью другого id).
fn mentions(line: &str, token: &str) -> bool {
    let bytes = line.as_bytes();
    let word = |i: usize| bytes.get(i).is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    line.match_indices(token).any(|(i, _)| (i == 0 || !word(i - 1)) && !word(i + token.len()))
}

/// Главное из отчёта: описание и первые строки исключения; у latest.log — последние ошибки.
fn summary(lines: &[&str]) -> Vec<String> {
    let exception = Regex::new(r"^(Caused by: |[\w.$]+(Exception|Error)\b)").unwrap();
    let mut out: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let stripped = line.trim();
        if stripped.starts_with("Description:") {
            out.push(stripped.to_string());
            if let Some(next) = lines[i + 1..].iter().take(5).find(|l| !l.trim().is_empty()) {
                out.push(next.trim().to_string());
            }
        } else if exception.is_match(stripped) && out.len() < 6 {
            out.push(stripped.chars().take(300).collect());
        }
    }
    if out.is_empty() {
        let errors: Vec<String> =
            lines.iter().filter(|l| l.contains("/ERROR]") || l.contains("Exception")).map(|l| l.trim().chars().take(300).collect()).collect();
        out = errors[errors.len().saturating_sub(5)..].to_vec();
    }
    let mut seen = HashSet::new();
    out.retain(|l| seen.insert(l.clone()));
    out.truncate(6);
    out
}

pub fn analyze(text: &str, entries: &[ModEntry], path: &Path) -> CrashReport {
    let lines: Vec<&str> = text.lines().collect();
    let lowered: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
    let suspected: &[String] = lowered.iter().position(|l| l.contains("suspected mod")).map(|i| &lowered[i..(i + 15).min(lowered.len())]).unwrap_or(&[]);
    let mut suspects = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let tokens = tokens(entry);
        if tokens.is_empty() {
            continue;
        }
        let mut score = 0u32;
        let mut reasons: Vec<String> = Vec::new();
        let mut reason = |r: &str| {
            if !reasons.iter().any(|x| x == r) {
                reasons.push(r.to_string());
            }
        };
        for token in &tokens {
            if suspected.iter().any(|l| mentions(l, token)) {
                score += 20;
                reason(tr!("назван в «Suspected Mods»"));
            }
            for line in lowered.iter().filter(|l| mentions(l, token)) {
                if line.contains("mixin") || line.contains("from mod") {
                    score += 6;
                    reason(tr!("ошибка Mixin этого мода"));
                } else if line.contains("exception") || line.contains("caused by") || line.contains("error") {
                    score += 4;
                    reason(tr!("упоминается в ошибке"));
                } else if line.trim_start().starts_with("at ") {
                    score += 1;
                    reason(tr!("код мода в стеке вызовов"));
                } else {
                    score += 1;
                }
            }
        }
        if score > 0 {
            suspects.push(Suspect { index, score, reasons });
        }
    }
    suspects.sort_by_key(|a| std::cmp::Reverse(a.score));
    suspects.truncate(8);
    CrashReport { path: path.to_path_buf(), summary: summary(&lines), suspects, diagnosis: diagnose(text) }
}

/// Читает файл (у огромного latest.log — последние 2 МБ) и разбирает его.
pub fn analyze_file(path: &Path, entries: &[ModEntry]) -> std::io::Result<CrashReport> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    const LIMIT: u64 = 2_000_000;
    if len > LIMIT {
        file.seek(SeekFrom::Start(len - LIMIT))?;
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)?;
    Ok(analyze(&String::from_utf8_lossy(&raw), entries, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, file: &str, ids: &[&str]) -> ModEntry {
        ModEntry {
            name: name.into(),
            file_name: file.into(),
            path: PathBuf::from(file),
            mod_ids: ids.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn suspects_and_summary() {
        let text = "---- Minecraft Crash Report ----\nDescription: Initializing game\n\njava.lang.RuntimeException: Mixin transformation failed\n\
                    Caused by: org.spongepowered.asm.mixin.throwables.MixinApplyError: Mixin [iris.mixins.json:MixinFoo] from mod iris failed\n\
                    \tat net.coderbot.iris.Iris.onInit(Iris.java:10)\n\tat me.jellysquid.sodium.Sodium.init(Sodium.java:5)\n\
                    -- Suspected Mods --\nSuspected Mods:\n\tIris (iris), Version: 1.8\n";
        let entries = vec![entry("Iris Shaders", "iris-1.8.jar", &["iris"]), entry("Sodium", "sodium-0.6.jar", &["sodium"]), entry("Lithium", "lithium.jar", &["lithium"])];
        let report = analyze(text, &entries, Path::new("crash.txt"));
        assert_eq!(report.suspects[0].index, 0);
        assert!(report.suspects[0].reasons.iter().any(|r| r.contains("Suspected")));
        assert!(report.suspects.iter().all(|s| s.index != 2));
        assert_eq!(report.summary[0], "Description: Initializing game");
        assert!(report.diagnosis.is_empty());
        assert!(!mentions("irisfoo", "iris") && mentions("(iris)", "iris"));
    }

    #[test]
    fn diagnoses() {
        let java = diagnose("java.lang.UnsupportedClassVersionError: x has been compiled by a more recent version of the Java Runtime (class file version 65.0), this version of the Java Runtime only recognizes class file versions up to 61.0");
        assert_eq!((java[0].kind.as_str(), java[0].java), ("java", 21));
        assert!(java[0].text.contains("Java 21") && java[0].text.contains("Java 17"));
        let fabric = diagnose("Mod 'Sodium Extra' (sodium-extra) 0.6 requires version 0.16.10 or later of 'Fabric Loader' (fabricloader), but only the wrong version is present: 0.15.11!");
        assert_eq!(fabric[0].kind, "loader");
        assert_eq!(fabric[0].version, "0.16.10");
        assert!(fabric[0].text.contains("Sodium Extra"));
        let forge = diagnose("Mod ID: 'neoforge', Requested by: 'create', Expected range: '[21.1.77,)', Actual version: '21.1.50'");
        assert_eq!(forge[0].version, "21.1.77");
        assert_eq!(diagnose("java.lang.OutOfMemoryError: Java heap space")[0].kind, "memory");
    }
}
