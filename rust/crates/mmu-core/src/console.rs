//! Консольный режим с флагами Python-версии (`cli.py`) — для серверов и планировщика задач.
//! После перехода на Rust-версию её .exe стоит на месте ModUpdater.exe, поэтому задания вида
//! `ModUpdater.exe --profile Server --update-all` должны работать как раньше.
//!
//! ```text
//! ModUpdater.exe --list-profiles
//! ModUpdater.exe --profile Server --check
//! ModUpdater.exe --profile Server --update-all
//! ModUpdater.exe --profile Server --rollback
//! ModUpdater.exe --game-dir D:\server --loader fabric --game-version 1.21.1 --update-all
//! ModUpdater.exe --profile Client --content shaders --update-all
//! ```
//!
//! Закреплённые версии и выключенные моды не обновляются.
//! Коды возврата: 0 — успех, 1 — часть не обновилась, 2 — ошибка параметров, 3 — файлы заняты,
//! 4 — в сборке есть проблемы (с `--fail-on-problems`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::config::{Config, Profile};
use crate::modrinth::Client;
use crate::scan::{self, ScanOptions};
use crate::transaction::{self, Transaction};
use crate::{background, content, game, install, snapshots, view, Channel, Content, Loader, ModEntry, Status};

pub const EXIT_OK: u8 = 0;
pub const EXIT_PARTIAL: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_LOCKED: u8 = 3;
pub const EXIT_PROBLEMS: u8 = 4;

const ACTIONS: [&str; 4] = ["--update-all", "--check", "--rollback", "--list-profiles"];
const VALUE_FLAGS: [&str; 7] = ["--profile", "--game-dir", "--channel", "--game-version", "--loader", "--content", "--world"];
const SWITCHES: [&str; 5] = ["--no-deps", "--force", "--no-snapshot", "--fail-on-problems", "--help"];

/// Запуск в консольном режиме (а не окна): есть действие или выбор сборки.
pub fn wants_console(args: &[String]) -> bool {
    args.iter().any(|a| ACTIONS.contains(&a.as_str()) || a.starts_with("--profile") || a.starts_with("--game-dir"))
}

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub action: String,
    pub profile: Option<String>,
    pub game_dir: Option<String>,
    pub channel: Option<String>,
    pub game_version: Option<String>,
    pub loader: Option<String>,
    pub content: String,
    pub world: Option<String>,
    pub no_deps: bool,
    pub force: bool,
    pub no_snapshot: bool,
    pub fail_on_problems: bool,
    pub help: bool,
}

/// Разбор флагов как у argparse: `--profile Server` и `--profile=Server`, ровно одно действие.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options { content: "mods".into(), ..Options::default() };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg, None),
        };
        if ACTIONS.contains(&flag) {
            if !o.action.is_empty() && o.action != flag {
                return Err(tr!("Можно указать только одно действие: {0}", ACTIONS.join(", ")));
            }
            o.action = flag.to_string();
        } else if SWITCHES.contains(&flag) || flag == "-h" {
            match flag {
                "--no-deps" => o.no_deps = true,
                "--force" => o.force = true,
                "--no-snapshot" => o.no_snapshot = true,
                "--fail-on-problems" => o.fail_on_problems = true,
                _ => o.help = true,
            }
        } else if VALUE_FLAGS.contains(&flag) {
            let value = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    args.get(i).cloned().ok_or_else(|| tr!("Для {0} нужно значение", flag))?
                }
            };
            let slot = match flag {
                "--profile" => &mut o.profile,
                "--game-dir" => &mut o.game_dir,
                "--channel" => &mut o.channel,
                "--game-version" => &mut o.game_version,
                "--loader" => &mut o.loader,
                "--world" => &mut o.world,
                _ => {
                    o.content = value;
                    i += 1;
                    continue;
                }
            };
            *slot = Some(value);
        } else if !matches!(flag, "--tray" | "--restarted" | "--quiet" | "--minimized") {
            return Err(tr!("Неизвестный параметр: {0}", arg));
        }
        i += 1;
    }
    if let Some(channel) = &o.channel {
        channel.parse::<Channel>().map_err(|_| tr!("Канал: release, beta или alpha"))?;
    }
    if let Some(loader) = &o.loader {
        if !matches!(loader.as_str(), "fabric" | "forge" | "neoforge" | "quilt") {
            return Err(tr!("Загрузчик: fabric, forge, neoforge или quilt").into());
        }
    }
    if !Content::ALL.iter().any(|c| c.key() == o.content) {
        return Err(tr!("--content: mods, shaders, resourcepacks или datapacks").into());
    }
    if o.action.is_empty() && !o.help {
        return Err(tr!("Укажите действие: {0}", ACTIONS.join(", ")));
    }
    Ok(o)
}

pub fn usage() -> String {
    tr!(
        "Minecraft Mod Updater {0} — консольный режим\n\n\
Действие (одно):\n  --update-all       обновить все моды сборки\n  --check            только проверить обновления, ничего не меняя\n  \
--rollback         откатить последнее изменение папки\n  --list-profiles    показать сборки\n\n\
Параметры:\n  --profile ИМЯ      сборка (по умолчанию — текущая в окне)\n  --game-dir ПАПКА   папка игры или сервера вместо папки сборки\n  \
--channel КАНАЛ    release, beta или alpha\n  --game-version В   версия Minecraft\n  --loader ЗАГРУЗЧИК fabric, forge, neoforge или quilt\n  \
--content ЧТО      mods, shaders, resourcepacks или datapacks\n  --world МИР        мир для датапаков (по умолчанию — последний сыгранный)\n  \
--no-deps          не ставить недостающие обязательные зависимости\n  --force            не проверять, запущена ли игра\n  \
--no-snapshot      не сохранять снимок сборки перед обновлением\n  --fail-on-problems код выхода 4, если в сборке есть проблемы\n\n\
Коды возврата: 0 — успех, 1 — часть не обновилась, 2 — ошибка параметров, 3 — файлы заняты, 4 — проблемы в сборке.",
        crate::VERSION
    )
}

/// Сколько дней ещё ждать новую версию по настройке «ставить версии не раньше чем через N дней».
pub fn waiting_days(entry: &ModEntry, min_age_days: f64) -> f64 {
    if min_age_days <= 0.0 {
        return 0.0;
    }
    let Some(published) = entry.latest.as_ref().and_then(|v| chrono::DateTime::parse_from_rfc3339(&v.date_published).ok()) else {
        return 0.0;
    };
    let age = (chrono::Utc::now() - published.with_timezone(&chrono::Utc)).num_seconds() as f64 / 86400.0;
    (min_age_days - age).max(0.0)
}

/// Что поставит «Обновить все»: обновления (и недостающие зависимости), кроме закреплённых, выключенных и слишком свежих.
pub fn collect_updates<'a>(entries: &'a [ModEntry], include_deps: bool, profile: &Profile, min_age_days: f64) -> Vec<&'a ModEntry> {
    let mut seen = std::collections::HashSet::new();
    entries
        .iter()
        .filter(|e| e.can_update() || (include_deps && e.can_install()))
        .filter(|e| !profile.pinned.contains_key(&e.key()) && waiting_days(e, min_age_days) == 0.0)
        .filter(|e| seen.insert(e.key()))
        .collect()
}

struct Out<'a>(&'a mut dyn Write);

impl Out<'_> {
    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.0, "{}", text.as_ref());
        let _ = self.0.flush();
    }
}

/// Консольный режим целиком: разбор флагов, работа, код возврата. Вывод — в `out`.
pub fn run(args: &[String], out: &mut dyn Write) -> u8 {
    let mut out = Out(out);
    let options = match parse(args) {
        Ok(o) if o.help => {
            out.line(usage());
            return EXIT_OK;
        }
        Ok(o) => o,
        Err(e) => {
            out.line(e);
            out.line("");
            out.line(usage());
            return EXIT_USAGE;
        }
    };
    let config = Config::load();
    match execute(&options, &config, &mut out) {
        Ok(code) => code,
        Err(e) => {
            out.line(tr!("Ошибка: {0}", format!("{e:#}")));
            EXIT_USAGE
        }
    }
}

fn execute(o: &Options, config: &Config, out: &mut Out) -> anyhow::Result<u8> {
    if o.action == "--list-profiles" {
        for (name, p) in &config.profiles {
            let mark = if *name == config.current_profile { "*" } else { " " };
            let path = if p.mods_path.is_empty() { tr!("(путь не задан)") } else { p.mods_path.as_str() };
            out.line(tr!("{0} {1}: {2} [{3}, {4}, канал {5}]", mark, name, path, p.game_version, p.loader, p.channel));
        }
        return Ok(EXIT_OK);
    }

    let mut name = o.profile.clone().unwrap_or_else(|| config.current_profile.clone());
    let mut profile = match config.profiles.get(&name) {
        Some(p) => p.clone(),
        None if o.game_dir.is_some() && o.profile.is_none() => Profile::default(),
        None => {
            let names: Vec<&str> = config.profiles.keys().map(String::as_str).collect();
            out.line(tr!("Профиль '{0}' не найден. Доступные: {1}", name, names.join(", ")));
            return Ok(EXIT_USAGE);
        }
    };
    if let Some(dir) = &o.game_dir {
        profile.mods_path = std::path::absolute(dir).unwrap_or_else(|_| PathBuf::from(dir)).display().to_string();
        if o.profile.is_none() {
            name = "(--game-dir)".into();
            profile.manual_mode = false;
        }
    }
    let content = Content::from_key(&o.content);
    let game_dir = profile.game_dir();
    let saved_world = profile.extra.get("datapack_world").and_then(|v| v.as_str()).map(str::to_string);
    let world = if content.per_world() { content::pick_world(&game_dir, o.world.as_deref().or(saved_world.as_deref())) } else { None };
    let dir = content.path(&game_dir, world.as_deref()).filter(|d| d.is_dir());
    let Some(dir) = dir else {
        let shown = content.path(&game_dir, world.as_deref()).unwrap_or_else(|| game_dir.join(content.folder()));
        out.line(tr!("Папка {0} не найдена: {1}", content.folder(), shown.display()));
        return Ok(EXIT_USAGE);
    };
    let mods_dir = Content::Mods.path(&game_dir, None).unwrap_or_else(|| game_dir.join("mods"));

    if o.action == "--rollback" {
        return rollback(&dir, &mods_dir, o.force, out);
    }

    let (detected_game, detected_loader) = background::resolve_versions(&profile);
    let game_version = o.game_version.clone().unwrap_or(detected_game);
    let loader: Loader = match &o.loader {
        Some(l) => l.parse().unwrap_or(detected_loader),
        None => detected_loader,
    };
    if game_version.is_empty() {
        out.line(tr!("Не удалось определить версию игры или загрузчик. Укажите --game-version и --loader."));
        return Ok(EXIT_USAGE);
    }
    let channel: Channel = o.channel.as_deref().unwrap_or(&profile.channel).parse().unwrap_or_default();
    out.line(tr!("Профиль: {0} | Minecraft {1} ({2}) | канал: {3}", name, game_version, loader, channel.key()));
    out.line(tr!("Папка: {0}", dir.display()));
    let options = ScanOptions { game_version, loader, channel, content };
    let report = scan::scan(&dir, &options, &Client::default(), &|_| {})?;
    for warning in &report.warnings {
        out.line(format!("⚠ {warning}"));
    }
    let min_age = config.settings.get("update_min_age_days").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let updates = collect_updates(&report.entries, !o.no_deps, &profile, min_age);
    let skipped: Vec<&str> = report
        .entries
        .iter()
        .filter(|e| e.download_url().is_some() && e.status == Status::UpdateAvailable && (e.disabled || profile.pinned.contains_key(&e.key())))
        .map(|e| e.name.as_str())
        .collect();
    if !skipped.is_empty() {
        out.line(tr!("Пропущены (закреплены или выключены): {0}", skipped.join(", ")));
    }
    let files = report.entries.iter().filter(|e| e.has_file()).count();
    out.line(tr!(
        "{0}: {1}, нет в каталогах (Modrinth, CurseForge): {2}, к установке/обновлению: {3}",
        content.title(),
        files,
        report.count(Status::NotFound),
        updates.len()
    ));
    for e in &updates {
        let current = if e.current_version().is_empty() { "—".to_string() } else { e.current_version().to_string() };
        out.line(format!("  • {}: {} -> {} [{}]", e.name, current, e.new_version().unwrap_or_default(), e.status.title()));
    }
    let problems = report_problems(&report.entries, out);

    if o.action == "--check" || updates.is_empty() {
        return Ok(if problems > 0 && o.fail_on_problems { EXIT_PROBLEMS } else { EXIT_OK });
    }
    if !o.force && (!install::locked_files(updates.iter().copied()).is_empty() || game::game_running(&mods_dir)) {
        out.line(tr!("Файлы модов заблокированы — похоже, игра или сервер запущены. Остановите их или используйте --force."));
        return Ok(EXIT_LOCKED);
    }
    if !o.no_snapshot && config.setting_bool("auto_snapshot", true) {
        if let Ok(Some(_)) = snapshots::create(&dir, "update_all", content, "") {
            snapshots::prune(&dir, config.setting_i64("snapshots_keep", 10).max(1) as usize);
            out.line(tr!("Снимок сборки сохранён (вернуть можно на странице «История» в программе)."));
        }
    }
    let mut tx = Transaction::new(&dir, "update");
    let client = Client::default();
    let outcomes = install::update_all(client.agent(), &updates, &dir, &mut tx, &|_, _, _| {}, &AtomicBool::new(false));
    let mut failed = 0;
    for (entry, outcome) in updates.iter().zip(&outcomes) {
        if outcome.is_ok() {
            out.line(format!("  ✓ {}: {}", entry.name, tr!("обновлён")));
        } else {
            failed += 1;
            out.line(format!("  ✗ {}: {outcome:?}", entry.name));
        }
    }
    out.line(tr!("Готово: успешно {0}, ошибок {1}.", updates.len() - failed, failed));
    if !tx.is_empty() {
        out.line(tr!("Отменить изменения: --rollback"));
    }
    Ok(if failed > 0 { EXIT_PARTIAL } else { EXIT_OK })
}

fn rollback(dir: &Path, mods_dir: &Path, force: bool, out: &mut Out) -> anyhow::Result<u8> {
    let Some(last) = transaction::list(dir).into_iter().next() else {
        out.line(tr!("Нет операций, которые можно откатить."));
        return Ok(EXIT_OK);
    };
    out.line(tr!(
        "Откат операции «{0}» от {1}: установлено {2}, в бэкапе {3}",
        last.manifest.kind,
        last.manifest.created.replace('T', " "),
        last.manifest.installed.len(),
        last.manifest.backed_up.len()
    ));
    if !force && game::game_running(mods_dir) {
        out.line(tr!("Файлы модов заблокированы — закройте игру/сервер или используйте --force."));
        return Ok(EXIT_LOCKED);
    }
    let errors = transaction::rollback(dir, &last);
    for e in &errors {
        out.line(format!("  ! {e}"));
    }
    out.line(if errors.is_empty() { tr!("Откат выполнен.") } else { tr!("Откат выполнен частично.") });
    Ok(if errors.is_empty() { EXIT_OK } else { EXIT_PARTIAL })
}

/// Проблемы сборки — то же, что карточка «Проблемы» в окне. Возвращает их число.
fn report_problems(entries: &[ModEntry], out: &mut Out) -> usize {
    let personal = view::Personal::default();
    let items: Vec<&ModEntry> = entries.iter().filter(|e| view::is_problem(e) && !e.disabled).collect();
    if !items.is_empty() {
        out.line(tr!("Проблемы: {0}", items.len()));
        for e in &items {
            let issues = view::entry_issues(e);
            let reasons = if issues.is_empty() { view::status_label(e, &personal).0.to_string() } else { issues.join(", ") };
            out.line(format!("  ! {}: {reasons}", e.name));
        }
    }
    items.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn python_flags() {
        assert!(wants_console(&args(&["--profile", "Server", "--update-all"])));
        assert!(wants_console(&args(&["--profile=Server", "--check"])));
        assert!(!wants_console(&args(&["--tray"])));
        assert!(!wants_console(&args(&["C:/x/pack.mrpack"])));
        let o = parse(&args(&["--profile=Server", "--update-all", "--content", "shaders", "--no-snapshot", "--loader", "fabric"])).unwrap();
        assert_eq!((o.action.as_str(), o.profile.as_deref(), o.content.as_str(), o.no_snapshot), ("--update-all", Some("Server"), "shaders", true));
        assert!(parse(&args(&["--check", "--update-all"])).is_err());
        assert!(parse(&args(&["--check", "--loader", "rift"])).is_err());
        assert!(parse(&args(&["--check", "--content", "maps"])).is_err());
        assert!(parse(&args(&["--profile", "X"])).is_err());
        assert!(parse(&args(&["--help"])).unwrap().help);
    }

    #[test]
    fn list_profiles_and_missing_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        let config: Config = serde_json::from_value(serde_json::json!({
            "current_profile": "A",
            "profiles": {"A": {"mods_path": dir.path().join("нет").display().to_string()}}
        }))
        .unwrap();
        let o = parse(&args(&["--list-profiles"])).unwrap();
        assert_eq!(execute(&o, &config, &mut Out(&mut out)).unwrap(), EXIT_OK);
        assert!(String::from_utf8_lossy(&out).starts_with("* A: "));
        let o = parse(&args(&["--check"])).unwrap();
        assert_eq!(execute(&o, &config, &mut Out(&mut Vec::new())).unwrap(), EXIT_USAGE);
        let o = parse(&args(&["--profile", "B", "--check"])).unwrap();
        assert_eq!(execute(&o, &config, &mut Out(&mut Vec::new())).unwrap(), EXIT_USAGE);
    }
}
