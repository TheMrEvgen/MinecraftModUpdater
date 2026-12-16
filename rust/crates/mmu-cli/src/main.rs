//! Консольная версия: для серверов, планировщика задач и проверки ядра.
//!
//! Коды возврата как у Python-версии: 0 — успех, 1 — часть модов не обновилась,
//! 2 — ошибка параметров, 3 — файлы заняты (игра запущена).

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand};
use mmu_core::detect;
use mmu_core::install;
use mmu_core::modrinth::Client;
use mmu_core::scan::{self, ScanOptions};
use mmu_core::transaction::{self, Transaction};
use mmu_core::{Channel, Loader, Status};

const EXIT_OK: u8 = 0;
const EXIT_PARTIAL: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_LOCKED: u8 = 3;

#[derive(Parser)]
#[command(name = "mmu", version = mmu_core::VERSION, about = "Minecraft Mod Updater — консольная версия (alpha)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Показать, что определилось по папке: mods, версия игры, загрузчик
    Detect { path: PathBuf },
    /// Проверить обновления, ничего не меняя
    Check {
        #[command(flatten)]
        target: Target,
        /// Вывести результат в JSON
        #[arg(long)]
        json: bool,
    },
    /// Обновить все моды, для которых есть новая версия
    Update {
        #[command(flatten)]
        target: Target,
        /// Не проверять, запущена ли игра
        #[arg(long)]
        force: bool,
    },
    /// Откатить последнее изменение папки mods
    Rollback { path: PathBuf },
}

#[derive(Args)]
struct Target {
    /// Папка игры, экземпляра Prism или сама папка mods
    path: PathBuf,
    /// Версия Minecraft (иначе определяется по папке)
    #[arg(long)]
    game_version: Option<String>,
    /// Загрузчик: fabric, quilt, forge, neoforge (иначе определяется по папке)
    #[arg(long)]
    loader: Option<Loader>,
    /// Канал обновлений: release, beta, alpha
    #[arg(long, default_value = "release")]
    channel: Channel,
}

impl Target {
    fn resolve(&self) -> Result<(PathBuf, ScanOptions)> {
        let found = detect::detect(&self.path);
        let Some(game_version) = self.game_version.clone().or(found.game_version) else {
            bail!("Не удалось определить версию игры — укажите --game-version");
        };
        let Some(loader) = self.loader.or(found.loader) else {
            bail!("Не удалось определить загрузчик — укажите --loader");
        };
        if !found.mods_dir.is_dir() {
            bail!("Папка mods не найдена: {}", found.mods_dir.display());
        }
        Ok((found.mods_dir, ScanOptions::mods(&game_version, loader, self.channel)))
    }
}

fn progress(message: &str) {
    eprint!("\r\x1b[2K{}", message.chars().take(110).collect::<String>());
}

fn end_progress() {
    eprint!("\r\x1b[2K");
}

fn run_scan(target: &Target) -> Result<(PathBuf, scan::ScanReport)> {
    let (mods_dir, options) = target.resolve()?;
    eprintln!("Папка: {}\nИгра: {} · {}", mods_dir.display(), options.game_version, options.loader);
    let report = scan::scan(&mods_dir, &options, &Client::default(), &progress);
    end_progress();
    let report = report?;
    for warning in &report.warnings {
        eprintln!("⚠ {warning}");
    }
    Ok((mods_dir, report))
}

fn print_table(report: &scan::ScanReport) {
    for e in &report.entries {
        let mut line = format!("{:<20} {}", e.status.title(), e.name);
        if !e.current_version().is_empty() {
            line += &format!("  {}", e.current_version());
        }
        if let Some(new) = e.new_version() {
            line += &format!(" → {new}");
        }
        if e.disabled {
            line += "  (выключен)";
        }
        if e.source() != "Modrinth" && e.status != Status::NotFound {
            line += &format!("  [{}]", e.source());
        }
        let issues = mmu_core::view::entry_issues(e);
        if !issues.is_empty() {
            line += &format!("  — {}", issues.join(", "));
        }
        if e.status == Status::Required && !e.required_by.is_empty() {
            line += &format!("  — нужен для: {}", e.required_by.join(", "));
        }
        if e.manual_url().is_some() {
            line += "  — скачать можно только с сайта CurseForge";
        }
        println!("{line}");
    }
    println!(
        "\nВсего: {} · обновлений: {} · не для этой версии: {} · не найдено: {} · дубликатов: {} · не хватает: {}",
        report.entries.iter().filter(|e| e.has_file()).count(),
        report.count(Status::UpdateAvailable),
        report.count(Status::WrongGame),
        report.count(Status::NotFound),
        report.count(Status::Duplicate),
        report.count(Status::Required),
    );
}

fn check(target: &Target, json: bool) -> Result<u8> {
    let (_, report) = run_scan(target)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report.entries)?);
    } else {
        print_table(&report);
    }
    Ok(EXIT_OK)
}

fn update(target: &Target, force: bool) -> Result<u8> {
    let (mods_dir, report) = run_scan(target)?;
    let updates: Vec<_> = report.updates().collect();
    if updates.is_empty() {
        println!("Обновлений нет.");
        return Ok(EXIT_OK);
    }
    if !force {
        let locked = install::locked_files(updates.iter().copied());
        if !locked.is_empty() {
            eprintln!("Файлы заняты — закройте игру или сервер (или запустите с --force):");
            for name in locked {
                eprintln!("  {name}");
            }
            return Ok(EXIT_LOCKED);
        }
    }
    println!("Обновляется модов: {}", updates.len());
    let mut tx = Transaction::new(&mods_dir, "update");
    let client = Client::default();
    let outcomes = install::update_all(
        client.agent(),
        &updates,
        &mods_dir,
        &mut tx,
        &|done, total, name| progress(&format!("Скачано {done}/{total}: {name}")),
        &AtomicBool::new(false),
    );
    end_progress();
    let mut failed = 0;
    for (entry, outcome) in updates.iter().zip(&outcomes) {
        match outcome {
            install::Outcome::Updated { from, to } => println!("✔ {}: {from} → {to}", entry.name),
            other => {
                failed += 1;
                println!("✘ {}: {other:?}", entry.name);
            }
        }
    }
    if !tx.is_empty() {
        println!("Бэкап: {} (откат: mmu rollback)", tx.dir().display());
    }
    Ok(if failed > 0 { EXIT_PARTIAL } else { EXIT_OK })
}

fn rollback(path: &Path) -> Result<u8> {
    let mods_dir = detect::detect(path).mods_dir;
    let Some(last) = transaction::list(&mods_dir).into_iter().next() else {
        println!("Откатывать нечего.");
        return Ok(EXIT_OK);
    };
    println!(
        "Откат операции «{}» от {}: установлено {}, в бэкапе {}",
        last.manifest.kind,
        last.manifest.created.replace('T', " "),
        last.manifest.installed.len(),
        last.manifest.backed_up.len()
    );
    let errors = transaction::rollback(&mods_dir, &last);
    for e in &errors {
        eprintln!("✘ {e}");
    }
    if errors.is_empty() {
        println!("Готово.");
    }
    Ok(if errors.is_empty() { EXIT_OK } else { EXIT_PARTIAL })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.command {
        Command::Detect { path } => {
            let d = detect::detect(path);
            println!("mods: {}", d.mods_dir.display());
            println!("игра: {}", d.game_version.as_deref().unwrap_or("не определена"));
            println!("загрузчик: {}", d.loader.map(|l| l.as_str()).unwrap_or("не определён"));
            Ok(EXIT_OK)
        }
        Command::Check { target, json } => check(target, *json),
        Command::Update { target, force } => update(target, *force),
        Command::Rollback { path } => rollback(path),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            end_progress();
            eprintln!("Ошибка: {e:#}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}
