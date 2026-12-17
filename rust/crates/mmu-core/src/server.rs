//! Сервер (перенос `server_pack.py` и `modpack_server.py`).
//!
//! «Сборка для сервера» — zip из модов сборки без «только для клиента», настроек (config, defaultconfigs) и
//! запуска: Fabric — готовый серверный jar и start.bat/start.sh; Forge и NeoForge — их установщик и
//! install.bat/install.sh (дальше — run.bat), память — в user_jvm_args.txt; Quilt — инструкция в README.
//! «Сервер из сборки» — то же в пустую папку для сборки из каталога; у сборки CurseForge сначала ищется
//! официальный серверный пакет автора. EULA Minecraft программа не принимает: это решение владельца сервера.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use zip::write::SimpleFileOptions;

use crate::loaders::{self, FABRIC_META};
use crate::model::ModEntry;
use crate::modpack::{self, PackFile, PackPlan, Progress};

pub const CONFIG_FOLDERS: &[&str] = &["config", "defaultconfigs"];
const CLIENT_ONLY: &str = "unsupported";

/// Мод не нужен (или вреден) на сервере: на Modrinth у него server_side = unsupported.
pub fn is_client_only(entry: &ModEntry) -> bool {
    entry.server_side == CLIENT_ONLY
}

/// (для сервера, только клиент) — включённые установленные моды без повторов.
pub fn split_entries(entries: &[ModEntry]) -> (Vec<&ModEntry>, Vec<&ModEntry>) {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|e| e.has_file() && !e.disabled && seen.insert(e.path.to_string_lossy().to_lowercase()))
        .partition(|e| !is_client_only(e))
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    let text = if path.extension().is_some_and(|e| e == "bat") { text.replace('\n', "\r\n") } else { text.to_string() };
    fs::write(path, text)?;
    Ok(())
}

fn memory_gb(memory_mb: u64) -> u64 {
    ((memory_mb as f64 / 1024.0).round() as u64).max(2)
}

/// Fabric: готовый серверный jar и скрипты запуска. Возвращает, чем запускать.
pub fn fabric_server(agent: &ureq::Agent, folder: &Path, game_version: &str, loader_version: &str, memory_mb: u64) -> Result<String> {
    let installers: Vec<Value> = agent.get(&format!("{FABRIC_META}/versions/installer")).call()?.into_json()?;
    let installer = installers
        .iter()
        .find(|i| i["stable"] == true)
        .or(installers.first())
        .and_then(|i| i["version"].as_str())
        .context(tr!("справочник Fabric не вернул установщик"))?;
    let url = format!("{FABRIC_META}/versions/loader/{game_version}/{loader_version}/{installer}/server/jar");
    loaders::download(agent, &url, &folder.join("fabric-server-launch.jar"))?;
    let command = format!("java -Xmx{}G -jar fabric-server-launch.jar nogui", memory_gb(memory_mb));
    write_text(&folder.join("start.bat"), &format!("@echo off\n{command}\npause\n"))?;
    write_text(&folder.join("start.sh"), &format!("#!/bin/sh\n{command}\n"))?;
    Ok("start.bat".into())
}

/// Forge / NeoForge: установщик и скрипт, который ставит сервер.
pub fn installer_server(agent: &ureq::Agent, folder: &Path, loader: &str, game_version: &str, loader_version: &str, memory_mb: u64) -> Result<String> {
    let name = format!("{loader}-installer.jar");
    loaders::download(agent, &crate::official::installer_url(loader, game_version, loader_version), &folder.join(&name))?;
    let command = format!("java -jar {name} --installServer");
    write_text(&folder.join("install.bat"), &format!("@echo off\n{command}\ndel {name}\necho.\necho Done: start run.bat\npause\n"))?;
    write_text(&folder.join("install.sh"), &format!("#!/bin/sh\n{command} && rm {name}\n"))?;
    write_text(&folder.join("user_jvm_args.txt"), &format!("-Xmx{}G\n", memory_gb(memory_mb)))?;
    Ok("install.bat".into())
}

/// Сервер загрузчика в папку; ошибка — только инструкция. Возвращает (чем запускать, предупреждение).
fn loader_server(agent: &ureq::Agent, folder: &Path, game_version: &str, loader: &str, loader_version: &str, memory_mb: u64) -> (String, Option<String>) {
    let result = match loader {
        "fabric" => fabric_server(agent, folder, game_version, loader_version, memory_mb),
        "forge" | "neoforge" => installer_server(agent, folder, loader, game_version, loader_version, memory_mb),
        _ => return ("README".into(), None),
    };
    match result {
        Ok(launcher) => (launcher, None),
        Err(e) => ("README".into(), Some(tr!("Сервер {0} не скачан ({1}) — в архиве только моды, настройки и инструкция.", loader, format!("{:#}", e)))),
    }
}

pub fn readme(loader: &str, game_version: &str, loader_version: &str, launcher: &str, client_only: &[String]) -> String {
    let mut lines = vec![tr!("Сборка для сервера: Minecraft {0}, {1} {2}.", game_version, loader, loader_version), String::new()];
    match launcher {
        "start.bat" => lines.extend([
            tr!("1. Запустите start.bat (Windows) или start.sh (Linux) — сервер скачает Minecraft и остановится.").to_string(),
            tr!("2. Прочитайте EULA Minecraft и, если согласны, поставьте eula=true в файле eula.txt.").into(),
            tr!("3. Запустите start.bat ещё раз.").into(),
        ]),
        "install.bat" => lines.extend([
            tr!("1. Запустите install.bat (Windows) или install.sh (Linux) — установится сервер {0}.", loader),
            tr!("2. Запустите run.bat (run.sh) — сервер создаст eula.txt и остановится.").into(),
            tr!("3. Прочитайте EULA Minecraft и, если согласны, поставьте eula=true в файле eula.txt.").into(),
            tr!("4. Запустите run.bat ещё раз. Память — в user_jvm_args.txt.").into(),
        ]),
        _ => lines.push(tr!("Установите сервер {0} {1} для Minecraft {2} установщиком с сайта загрузчика и положите рядом папки mods и config из этого архива.", loader, loader_version, game_version)),
    }
    lines.extend([String::new(), tr!("Нужна Java той же версии, что и для игры.").into(), "https://www.minecraft.net/eula".into()]);
    if !client_only.is_empty() {
        lines.push(String::new());
        lines.push(tr!("Не вошли (только для клиента):").into());
        lines.extend(client_only.iter().map(|n| format!("  - {n}")));
    }
    lines.join("\n") + "\n"
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn zip_folder(folder: &Path, target: &Path) -> Result<()> {
    let mut files = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.path().is_dir() {
                walk(&entry.path(), out);
            } else {
                out.push(entry.path());
            }
        }
    }
    walk(folder, &mut files);
    let mut part_name = target.file_name().unwrap_or_default().to_os_string();
    part_name.push(".part");
    let part = target.with_file_name(part_name);
    let mut zip = zip::ZipWriter::new(File::create(&part)?);
    for file in files {
        let name = file.strip_prefix(folder).unwrap_or(&file).to_string_lossy().replace('\\', "/");
        let mut options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true);
        if name.ends_with(".sh") {
            options = options.unix_permissions(0o755); // Исполняемый после распаковки на Linux
        }
        zip.start_file(name, options)?;
        std::io::copy(&mut File::open(&file)?, &mut zip)?;
    }
    zip.finish()?;
    fs::rename(&part, target)?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct PackResult {
    pub path: PathBuf,
    pub mods: usize,
    /// Чем запускать: start.bat, install.bat или README
    pub launcher: String,
    pub warnings: Vec<String>,
}

/// Собирает zip для сервера. Без интернета или для неизвестного загрузчика — только моды, настройки и README.
#[allow(clippy::too_many_arguments)]
pub fn build_pack(
    agent: &ureq::Agent,
    target_zip: &Path,
    mod_paths: &[PathBuf],
    game_dir: &Path,
    game_version: &str,
    loader: &str,
    loader_version: &str,
    memory_mb: u64,
    client_only: &[String],
    progress: &dyn Fn(&str),
) -> Result<PackResult> {
    let folder = std::env::temp_dir().join(format!("modupdater-server-{}", &modpack::random_hex()[..10]));
    let result = (|| -> Result<PackResult> {
        let mods = folder.join("mods");
        fs::create_dir_all(&mods)?;
        progress(tr!("Копируем моды…"));
        for path in mod_paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            fs::copy(path, mods.join(crate::jar::enabled_name(&name)))?;
        }
        for name in CONFIG_FOLDERS {
            if game_dir.join(name).is_dir() {
                copy_tree(&game_dir.join(name), &folder.join(name))?;
            }
        }
        progress(&tr!("Скачиваем сервер {0}…", loader));
        let (launcher, warning) = loader_server(agent, &folder, game_version, loader, loader_version, memory_mb);
        write_text(&folder.join("README_SERVER.txt"), &readme(loader, game_version, loader_version, &launcher, client_only))?;
        progress(tr!("Упаковываем архив…"));
        if let Some(parent) = target_zip.parent() {
            fs::create_dir_all(parent)?;
        }
        zip_folder(&folder, target_zip)?;
        Ok(PackResult { path: target_zip.into(), mods: mod_paths.len(), launcher, warnings: warning.into_iter().collect() })
    })();
    let _ = fs::remove_dir_all(&folder);
    result
}

// --- Сервер из готовой сборки ---

#[derive(Debug, Clone, Default)]
pub struct ServerResult {
    pub folder: PathBuf,
    pub mods: usize,
    /// Взят официальный серверный пакет автора
    pub official: bool,
    pub launcher: String,
    pub client_only: Vec<String>,
    pub errors: Vec<String>,
}

/// Официальный серверный пакет выпуска CurseForge: (адрес, имя файла).
fn official_server_pack(cf: &crate::curseforge::Client, plan: &PackPlan, project_id: &str) -> Option<(String, String)> {
    let mod_id = crate::curseforge::mod_id(project_id)?;
    let file_id: u64 = plan.source.as_ref()?.id.parse().ok()?;
    let data = cf.file(mod_id, file_id).ok()?;
    let server_id = data["serverPackFileId"].as_u64().filter(|&i| i != 0)?;
    let server = cf.file(mod_id, server_id).ok()?;
    let url = server["downloadUrl"].as_str().filter(|u| !u.is_empty())?;
    Some((url.to_string(), server["fileName"].as_str().unwrap_or("server.zip").to_string()))
}

/// Файлы .mrpack, нужные серверу: env.server не «unsupported» (в том числе только серверные — их нет в плане).
fn mrpack_server_files(plan: &PackPlan) -> Result<Vec<PackFile>> {
    let mut text = String::new();
    zip::ZipArchive::new(File::open(&plan.archive)?)?.by_name("modrinth.index.json")?.read_to_string(&mut text)?;
    let index: Value = serde_json::from_str(&text)?;
    let mut out = Vec::new();
    for item in index["files"].as_array().into_iter().flatten() {
        let path = item["path"].as_str().unwrap_or("").replace('\\', "/");
        let Some(url) = item["downloads"].as_array().and_then(|d| d.first()).and_then(Value::as_str) else { continue };
        if item["env"]["server"] == CLIENT_ONLY || modpack::safe_relative(&path).is_none() {
            continue;
        }
        let hashes = item["hashes"]
            .as_object()
            .map(|h| h.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
            .unwrap_or_default();
        out.push(PackFile {
            name: path.rsplit('/').next().unwrap_or(&path).to_string(),
            path,
            url: Some(url.into()),
            hashes,
            size: item["fileSize"].as_u64().unwrap_or(0),
            ..Default::default()
        });
    }
    Ok(out)
}

/// Пути файлов, которые на Modrinth помечены «только для клиента» (тот же файл по SHA-1).
pub fn client_only_by_modrinth(client: &crate::modrinth::Client, files: &[PackFile]) -> Result<HashSet<String>> {
    let by_sha: HashMap<String, &PackFile> =
        files.iter().filter_map(|f| f.hashes.get("sha1").map(|s| (s.to_lowercase(), f))).collect();
    if by_sha.is_empty() {
        return Ok(HashSet::new());
    }
    let shas: Vec<String> = by_sha.keys().cloned().collect();
    let versions = client.versions_by_hashes(&shas)?;
    let mut ids: Vec<String> = versions.values().map(|v| v.project_id.clone()).collect::<HashSet<_>>().into_iter().collect();
    ids.sort();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let projects = client.projects(&ids)?;
    Ok(versions
        .iter()
        .filter(|(_, v)| projects.get(&v.project_id).is_some_and(|p| p.server_side == CLIENT_ONLY))
        .filter_map(|(sha, _)| by_sha.get(sha).map(|f| f.path.clone()))
        .collect())
}

/// (файлы для сервера, названия убранных «только для клиента»).
pub fn server_files(client: &crate::modrinth::Client, plan: &PackPlan) -> (Vec<PackFile>, Vec<String>) {
    let (files, mut dropped) = if plan.kind == "mrpack" {
        let files = mrpack_server_files(plan).unwrap_or_default();
        let kept: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
        let dropped: Vec<String> = plan.files.iter().filter(|f| !kept.contains(f.path.as_str())).map(|f| f.name.clone()).collect();
        (files, dropped)
    } else {
        (plan.files.iter().filter(|f| f.url.is_some() && !f.world).cloned().collect(), Vec::new())
    };
    // Авторы часто ставят всем модам «required» — поэтому сверяемся с Modrinth (без сети — ставим всё)
    let client_only = client_only_by_modrinth(client, &files).unwrap_or_default();
    dropped.extend(files.iter().filter(|f| client_only.contains(&f.path)).map(|f| f.name.clone()));
    dropped.sort_by_key(|n| n.to_lowercase());
    dropped.dedup();
    (files.into_iter().filter(|f| !client_only.contains(&f.path)).collect(), dropped)
}

fn extract(archive: &Path, folder: &Path, prefixes: &[String]) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    for i in 0..zip.len() {
        let mut member = zip.by_index(i)?;
        if member.is_dir() {
            continue;
        }
        let name = member.name().to_string();
        let Some(relative) = prefixes.iter().find_map(|p| name.strip_prefix(p.as_str())).and_then(modpack::safe_relative) else { continue };
        let dest = folder.join(relative);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&dest)?;
        std::io::copy(&mut member, &mut out)?;
        out.flush()?;
    }
    Ok(())
}

/// Собирает сервер сборки в пустую папку. Ошибка — папка не пустая, отмена или нет сети для пакета автора.
#[allow(clippy::too_many_arguments)]
pub fn build_modpack_server(
    client: &crate::modrinth::Client,
    cf: &crate::curseforge::Client,
    plan: &PackPlan,
    project_id: &str,
    folder: &Path,
    memory_mb: u64,
    progress: Progress,
    cancelled: &AtomicBool,
) -> Result<ServerResult> {
    if !modpack::folder_is_empty(folder) {
        bail!(tr!("Папка для сервера должна быть пустой: {0}", folder.display()));
    }
    fs::create_dir_all(folder)?;
    let agent = client.agent();
    let mut result = ServerResult { folder: folder.into(), ..Default::default() };
    if let Some((url, filename)) = official_server_pack(cf, plan, project_id) {
        progress(0, 1, &tr!("Скачиваем официальный серверный пакет {0}…", filename));
        let archive = folder.join(&filename);
        loaders::download(agent, &url, &archive)?;
        let mut zip = zip::ZipArchive::new(File::open(&archive)?).context(tr!("серверный пакет — не архив"))?;
        for i in 0..zip.len() {
            let mut member = zip.by_index(i)?;
            let Some(relative) = (!member.is_dir()).then(|| modpack::safe_relative(member.name())).flatten() else { continue };
            let dest = folder.join(relative);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            std::io::copy(&mut member, &mut File::create(&dest)?)?;
        }
        drop(zip);
        let _ = fs::remove_file(&archive);
        result.official = true;
        result.launcher = "README".into();
        return Ok(result);
    }
    progress(0, 1, tr!("Выясняем, какие файлы нужны серверу…"));
    let (files, client_only) = server_files(client, plan);
    result.client_only = client_only;
    let jobs: Vec<(&PackFile, PathBuf)> =
        files.iter().filter_map(|f| modpack::safe_relative(&f.path).map(|r| (f, folder.join(r)))).collect();
    for (_, dest) in &jobs {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
    }
    let failed = modpack::download_to(agent, &jobs, progress, cancelled)?;
    let failed_paths: HashSet<&str> = failed.iter().map(|(p, _)| p.as_str()).collect();
    result.errors = failed.iter().map(|(p, e)| format!("{p}: {e}")).collect();
    result.mods = files.iter().filter(|f| f.path.starts_with("mods/") && !failed_paths.contains(f.path.as_str())).count();
    progress(jobs.len(), jobs.len(), tr!("Распаковываем настройки сборки…"));
    // Настройки: у .mrpack — общие и серверные (клиентские — нет), у CurseForge — overrides
    let prefixes = if plan.kind == "mrpack" { vec!["overrides/".to_string(), "server-overrides/".to_string()] } else { plan.overrides.clone() };
    extract(&plan.archive, folder, &prefixes)?;
    let loader = plan.loader.clone().unwrap_or_default();
    let game = plan.game_version.clone().unwrap_or_default();
    let loader_version = plan.loader_version.clone().unwrap_or_default();
    progress(jobs.len(), jobs.len(), &tr!("Скачиваем сервер {0}…", loader));
    let (launcher, warning) = loader_server(agent, folder, &game, &loader, &loader_version, memory_mb);
    if let Some(warning) = warning {
        result.errors.push(warning);
    }
    write_text(&folder.join("README_SERVER.txt"), &readme(&loader, &game, &loader_version, &launcher, &result.client_only))?;
    result.launcher = launcher;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readme_and_split() {
        let text = readme("fabric", "1.21.1", "0.16.9", "start.bat", &["Sodium".into()]);
        assert!(text.contains("start.bat"));
        assert!(text.contains("  - Sodium"));
        let a = ModEntry { path: "C:/m/a.jar".into(), server_side: "unsupported".into(), ..Default::default() };
        let b = ModEntry { path: "C:/m/b.jar".into(), server_side: "required".into(), ..Default::default() };
        let c = ModEntry { path: "C:/m/c.jar".into(), disabled: true, ..Default::default() };
        let entries = vec![a, b.clone(), b, c];
        let (server, client) = split_entries(&entries);
        assert_eq!((server.len(), client.len()), (1, 1));
        assert_eq!(memory_gb(4096), 4);
        assert_eq!(memory_gb(1024), 2);
    }

    #[test]
    fn mrpack_server_files_keep_server_only() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("p.mrpack");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("modrinth.index.json", SimpleFileOptions::default()).unwrap();
        zip.write_all(
            serde_json::json!({"files": [
                {"path": "mods/client.jar", "env": {"client": "required", "server": "unsupported"}, "downloads": ["https://cdn.modrinth.com/c.jar"]},
                {"path": "mods/server.jar", "env": {"client": "unsupported", "server": "required"}, "downloads": ["https://cdn.modrinth.com/s.jar"]},
                {"path": "../evil.jar", "downloads": ["https://cdn.modrinth.com/e.jar"]}
            ]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
        let plan = PackPlan { archive, kind: "mrpack".into(), ..Default::default() };
        let files = mrpack_server_files(&plan).unwrap();
        assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["mods/server.jar"]);
    }
}
