//! Проверка папки mods: что стоит, что знает Modrinth, что можно обновить.
//!
//! Перенос `scanner.scan_mods`: Modrinth, затем CurseForge по отпечатку файла; недостающие и несовместимые
//! зависимости, конфликты версий, известные несовместимые пары, дубли из двух каталогов.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use serde_json::Value;

use crate::cache::{self, FileRecord, ScanCache};
use crate::catalog;
use crate::content::Content;
use crate::curseforge;
use crate::github;
use crate::hash;
use crate::jar;
use crate::model::{Channel, Loader, ModEntry, Status};
use crate::modrinth::{self, Client, Project, Version};

/// Что проверять.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub game_version: String,
    pub loader: Loader,
    pub channel: Channel,
    pub content: Content,
}

impl ScanOptions {
    pub fn mods(game_version: &str, loader: Loader, channel: Channel) -> Self {
        Self { game_version: game_version.to_string(), loader, channel, content: Content::Mods }
    }
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub entries: Vec<ModEntry>,
    /// Некритичные сбои (например, не удалось получить названия проектов)
    pub warnings: Vec<String>,
}

impl ScanReport {
    pub fn updates(&self) -> impl Iterator<Item = &ModEntry> {
        self.entries.iter().filter(|e| e.can_update())
    }

    pub fn count(&self, status: Status) -> usize {
        self.entries.iter().filter(|e| e.status == status).count()
    }
}

/// Файлы модов в папке (включая выключенные), по алфавиту.
pub fn list_mod_files(mods_dir: &Path) -> Result<Vec<PathBuf>> {
    list_files(mods_dir, Content::Mods)
}

/// Файлы контента в папке (включая выключенные), по алфавиту. Нет папки — пустой список.
pub fn list_files(dir: &Path, content: Content) -> Result<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| tr!("не открывается папка {0}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path())
        .filter(|p| p.file_name().map(|n| content.matches(&n.to_string_lossy())).unwrap_or(false))
        .collect();
    files.sort();
    Ok(files)
}

fn file_date(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Локальные сведения о файлах, без сети.
pub fn index_local(mods_dir: &Path, progress: &dyn Fn(&str)) -> Result<Vec<ModEntry>> {
    index_content(mods_dir, Content::Mods, progress)
}

/// Локальные сведения о файлах любого типа контента, без сети.
pub fn index_content(dir: &Path, content: Content, progress: &dyn Fn(&str)) -> Result<Vec<ModEntry>> {
    index_content_with(dir, content, None, progress)
}

/// То же с кэшем: SHA-1 и метаданные неизменённых файлов (тот же размер и время) берутся из него.
pub fn index_content_with(
    dir: &Path,
    content: Content,
    mut cache: Option<&mut ScanCache>,
    progress: &dyn Fn(&str),
) -> Result<Vec<ModEntry>> {
    let files = list_files(dir, content)?;
    let known = cache.as_ref().map(|c| c.files_in(dir)).unwrap_or_default();
    let total = files.len();
    let mut records: Vec<Option<FileRecord>> = Vec::with_capacity(total);
    let mut fresh: Vec<usize> = Vec::new();
    for (i, path) in files.iter().enumerate() {
        let Ok(stat) = fs::metadata(path) else {
            records.push(None);
            continue;
        };
        let (size, mtime) = (stat.len(), cache::mtime_ns(&stat));
        match known.get(path).filter(|r| r.size == size && r.mtime_ns == mtime) {
            Some(r) => records.push(Some(r.clone())),
            None => {
                records.push(Some(FileRecord { size, mtime_ns: mtime, sha1: String::new(), meta: Default::default() }));
                fresh.push(i);
            }
        }
    }
    if !fresh.is_empty() {
        progress(&tr!("Чтение {0} новых или изменённых файлов из {1}…", fresh.len(), total));
        let read = parallel_map(&fresh, 4, |&i| {
            let path = &files[i];
            let file_name = path.file_name().unwrap().to_string_lossy().into_owned();
            let meta = if content == Content::Mods {
                jar::read_meta(path)
            } else {
                let name = jar::enabled_name(&file_name);
                jar::JarMeta { name: name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string(), ..Default::default() }
            };
            hash::sha1(path).map(|sha1| (sha1, meta)).with_context(|| tr!("не читается {0}", file_name))
        });
        let mut new_records = Vec::new();
        for (&i, result) in fresh.iter().zip(read) {
            let (sha1, meta) = result?;
            let record = records[i].as_mut().unwrap();
            record.sha1 = sha1;
            record.meta = meta;
            new_records.push((files[i].clone(), record.clone()));
        }
        if let Some(cache) = cache.as_mut() {
            let _ = cache.put_files(&new_records);
        }
    }
    if let Some(cache) = cache.as_mut() {
        let _ = cache.forget_missing(dir, &files);
    }
    let mut out = Vec::with_capacity(total);
    for (path, record) in files.into_iter().zip(records) {
        let Some(FileRecord { size, sha1, meta, .. }) = record else { continue };
        let file_name = path.file_name().unwrap().to_string_lossy().into_owned();
        out.push(ModEntry {
            disabled: jar::is_disabled(&file_name),
            size,
            date: file_date(&path),
            file_name,
            name: meta.name,
            local_version: meta.version,
            sha1,
            project_id: meta.modrinth_id,
            mod_ids: meta.ids,
            jar_urls: meta.urls,
            description: meta.description,
            status: Status::NotChecked,
            path,
            ..Default::default()
        });
    }
    Ok(out)
}

/// Почему установленная версия не подходит сборке. None — подходит или сведений нет.
pub fn wrong_game_reason(info: &Version, game_version: &str, loader: Loader) -> Option<String> {
    let games: Vec<&str> = info.game_versions.iter().map(String::as_str).filter(|g| !g.is_empty()).collect();
    if !game_version.is_empty() && !games.is_empty() && !crate::compat::fits_game(game_version, &games) {
        let tail = &games[games.len().saturating_sub(2)..];
        let more = if games.len() > 2 { "…" } else { "" };
        return Some(tr!("сделан для Minecraft {0}{1} — версии для {2} пока нет", tail.join(", "), more, game_version));
    }
    let loaders: Vec<String> = info.loaders.iter().map(|l| l.to_ascii_lowercase()).collect();
    let known: Vec<&str> = Loader::ALL.iter().map(|l| l.as_str()).filter(|k| loaders.iter().any(|l| l == k)).collect();
    if !known.is_empty() && !known.contains(&loader.as_str()) {
        if loader == Loader::Quilt && known.contains(&"fabric") {
            return None; // Quilt запускает моды Fabric
        }
        if loader == Loader::NeoForge && known.contains(&"forge") && game_version == "1.20.1" {
            return None; // NeoForge для 1.20.1 совместим с Forge
        }
        let mut names = known.clone();
        names.sort_unstable();
        return Some(tr!("сделан для {0} — версии для {1} пока нет", names.join(", "), loader));
    }
    None
}

/// Ключ для сравнения модов из разных каталогов: только латинские буквы и цифры.
pub fn match_key(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Короче — слишком много случайных совпадений («api», «lib»)
const MIN_KEY: usize = 3;

/// Ключи установленного мода: адрес проекта, название, id модов из jar и имя файла без версии.
fn entry_keys(e: &ModEntry) -> Vec<String> {
    let mut keys = vec![match_key(e.slug.as_deref().unwrap_or("")), match_key(&e.name)];
    keys.extend(e.mod_ids.iter().map(|i| match_key(i)));
    let stem = jar::enabled_name(&e.file_name).to_lowercase();
    let re = regex::Regex::new(r"[-_+ ]v?\d").unwrap();
    keys.push(match_key(re.split(&stem).next().unwrap_or("")));
    keys.into_iter().filter(|k| k.len() >= MIN_KEY).collect()
}

/// Известные несовместимые пары модов, которые каталоги не отмечают (часто их нет на Modrinth вовсе).
pub(crate) const KNOWN_CONFLICTS: [(&str, &str); 13] = [
    ("sodium", "optifine"), ("sodium", "optifabric"), ("iris", "optifine"), ("iris", "optifabric"),
    ("embeddium", "optifine"), ("rubidium", "optifine"), ("oculus", "optifine"),
    ("sodium", "embeddium"), ("sodium", "rubidium"), ("embeddium", "rubidium"),
    ("starlight", "phosphor"), ("lithium", "canary"), ("lithium", "radium"),
];

pub(crate) fn conflict_ids(e: &ModEntry) -> Vec<&'static str> {
    let names = KNOWN_CONFLICTS.iter().flat_map(|(a, b)| [*a, *b]);
    if let Some(slug) = e.slug.as_deref().filter(|s| !s.is_empty() && e.source() == "Modrinth") {
        return names.filter(|n| *n == slug).take(1).collect();
    }
    let text = format!("{} {}", e.name, e.file_name).to_lowercase().replace(' ', "");
    let mut out: Vec<&str> = names.filter(|n| text.contains(n)).collect();
    out.dedup();
    out
}

/// Предупреждения о несовместимых модах, установленных одновременно (выключенные не считаются).
pub fn mark_known_conflicts(entries: &mut [ModEntry]) {
    let mut present: HashMap<&str, usize> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        if e.has_file() && !e.disabled && e.status != Status::Duplicate {
            for id in conflict_ids(e) {
                present.entry(id).or_insert(i);
            }
        }
    }
    let mut add: Vec<(usize, String)> = Vec::new();
    for (a, b) in KNOWN_CONFLICTS {
        if let (Some(&i), Some(&j)) = (present.get(a), present.get(b)) {
            if i != j {
                add.push((i, tr!("несовместим с {0}", entries[j].name)));
                add.push((j, tr!("несовместим с {0}", entries[i].name)));
            }
        }
    }
    for (i, text) in add {
        if !entries[i].issues.contains(&text) {
            entries[i].issues.push(text);
        }
    }
}

/// Запуск `f` для каждого элемента в `threads` потоков; результаты — в том же порядке.
pub(crate) fn parallel_map<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<Option<R>>> = std::sync::Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(items.len()).max(1) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    results.into_inner().unwrap().into_iter().map(|r| r.unwrap()).collect()
}

/// Недостающая обязательная зависимость: кому нужна и что поставить.
struct Missing {
    project_id: String,
    project: Option<Project>,
    latest: Option<Version>,
    parents: Vec<usize>,
}

fn apply_project(entry: &mut ModEntry, project: &Project) {
    if !project.title.is_empty() {
        entry.name = project.title.clone();
    }
    entry.icon_url = project.icon_url.clone();
    entry.slug = Some(project.slug.clone()).filter(|s| !s.is_empty());
    entry.description = project.description.clone();
    entry.client_side = project.client_side.clone();
    entry.server_side = project.server_side.clone();
    entry.categories = project.categories.clone();
    entry.project_updated = project.updated.clone();
    if !project.page_url.is_empty() {
        entry.web_url = Some(project.page_url.clone());
    }
}

/// Полная проверка: файлы → Modrinth → CurseForge → обновления, зависимости, статусы.
pub fn scan(mods_dir: &Path, options: &ScanOptions, client: &Client, progress: &dyn Fn(&str)) -> Result<ScanReport> {
    let cf = curseforge::Client::default();
    let mut cache = ScanCache::open_default();
    scan_with(mods_dir, options, client, cf.available().then_some(&cf), cache.as_mut(), progress)
}

pub fn scan_with(
    mods_dir: &Path,
    options: &ScanOptions,
    client: &Client,
    cf: Option<&curseforge::Client>,
    mut cache: Option<&mut ScanCache>,
    progress: &dyn Fn(&str),
) -> Result<ScanReport> {
    let mut entries = index_content_with(mods_dir, options.content, cache.as_deref_mut(), progress)?;
    let mut report = ScanReport::default();
    if entries.is_empty() {
        return Ok(report);
    }
    let has_deps = options.content.has_dependencies();
    let loaders = options.content.loaders(options.loader);

    progress(&tr!("Запрос сведений о {0} файлах с Modrinth…", entries.len()));
    let hashes: Vec<String> = entries.iter().map(|e| e.sha1.clone()).collect();
    // Modrinth недоступен — показываем то, что запомнили при прошлых проверках
    let installed = match client.versions_by_hashes(&hashes) {
        Ok(found) => {
            if let Some(cache) = cache.as_mut() {
                let _ = cache.put_versions(&found);
            }
            found
        }
        Err(e) => match cache.as_ref().map(|c| c.versions(&hashes)).filter(|v| !v.is_empty()) {
            Some(known) => {
                report.warnings.push(tr!("Modrinth не ответил — показаны сведения прошлой проверки ({0})", format!("{:#}", e)));
                known
            }
            None => return Err(e).context(tr!("Modrinth не ответил — проверьте интернет")),
        },
    };
    for entry in &mut entries {
        entry.status = Status::NotFound;
        if let Some(version) = installed.get(&entry.sha1) {
            entry.project_id = Some(version.project_id.clone());
            entry.installed = Some(version.clone());
            entry.status = Status::UpToDate;
            if let Some(date) = version.date_published.get(..10) {
                entry.date = date.to_string();
            }
        }
    }

    // Несколько файлов одного проекта: основной — самый свежий, остальные — дубликаты
    let main_of = mark_duplicates(&mut entries);

    let main_hashes: Vec<String> = main_of.values().map(|&i| entries[i].sha1.clone()).collect();
    progress(&tr!("Проверка обновлений для {0} модов…", main_hashes.len()));
    let latest = match client.latest_by_hashes(&main_hashes, &options.game_version, &loaders, options.channel.version_types()) {
        Ok(latest) => latest,
        Err(e) => {
            report.warnings.push(tr!("Не удалось получить последние версии: {0}", format!("{:#}", e)));
            HashMap::new()
        }
    };

    // Зависимости: по последней версии, а если её нет — по установленной
    let mut missing: Vec<Missing> = Vec::new();
    let mut requirements: HashMap<String, HashSet<String>> = HashMap::new();
    let mut incompatible: Vec<(usize, String)> = Vec::new();
    if has_deps {
        for &i in main_of.values() {
            let version = latest.get(&entries[i].sha1).or(entries[i].installed.as_ref()).cloned().unwrap_or_default();
            entries[i].deps = version
                .dependencies
                .iter()
                .filter_map(|d| Some((d.project_id.clone().filter(|p| !p.is_empty())?, d.dependency_type.clone())))
                .collect();
            for dep in &version.dependencies {
                if let (Some(pid), Some(v)) = (&dep.project_id, &dep.version_id) {
                    if dep.dependency_type == "required" {
                        requirements.entry(pid.clone()).or_default().insert(v.clone());
                    }
                }
            }
        }
        // Как в Python-версии: проблемы зависимостей — у основных модов (не зависимостей других модов).
        // Мод-зависимость часто несёт свои зависимости внутри jar, а каталог всё равно пишет их обязательными
        let linking = |kind: &str| kind == "required" || kind == "optional";
        let dependency_ids: HashSet<&String> =
            main_of.values().flat_map(|&i| entries[i].deps.iter().filter(|(_, k)| linking(k)).map(|(p, _)| p)).collect();
        let mut standalone: Vec<usize> = main_of.iter().filter(|(p, _)| !dependency_ids.contains(p)).map(|(_, &i)| i).collect();
        let nested: HashSet<&String> =
            standalone.iter().flat_map(|&i| entries[i].deps.iter().filter(|(_, k)| linking(k)).map(|(p, _)| p)).collect();
        standalone.extend(main_of.iter().filter(|(p, _)| dependency_ids.contains(p) && !nested.contains(p)).map(|(_, &i)| i));
        standalone.sort_unstable();
        for i in standalone {
            for (pid, kind) in entries[i].deps.clone() {
                match kind.as_str() {
                    "required" if !main_of.contains_key(&pid) => match missing.iter_mut().find(|m| m.project_id == pid) {
                        Some(m) => m.parents.push(i),
                        None => missing.push(Missing { project_id: pid, project: None, latest: None, parents: vec![i] }),
                    },
                    "incompatible" if main_of.contains_key(&pid) => incompatible.push((i, pid)),
                    _ => {}
                }
            }
        }
        requirements.retain(|pid, _| missing.iter().any(|m| &m.project_id == pid) || main_of.contains_key(pid));
    }
    if !missing.is_empty() {
        progress(&tr!("Поиск {0} недостающих зависимостей…", missing.len()));
        let ids: Vec<String> = missing.iter().map(|m| m.project_id.clone()).collect();
        let found = parallel_map(&ids, 4, |pid| {
            catalog::latest_version(client, pid, &options.game_version, &loaders, options.channel).ok().flatten()
        });
        for (m, v) in missing.iter_mut().zip(found) {
            m.latest = v;
        }
    }

    let mut ids: Vec<String> = main_of.keys().cloned().chain(missing.iter().map(|m| m.project_id.clone())).collect();
    ids.sort();
    ids.dedup();
    progress(&tr!("Запрос сведений о {0} проектах…", ids.len()));
    let projects = client.projects(&ids).unwrap_or_else(|e| {
        report.warnings.push(tr!("Не удалось получить названия модов: {0}", format!("{:#}", e)));
        HashMap::new()
    });
    for m in &mut missing {
        m.project = projects.get(&m.project_id).cloned();
    }

    for entry in &mut entries {
        let Some(pid) = entry.project_id.clone() else { continue };
        if let Some(project) = projects.get(&pid) {
            apply_project(entry, project);
        }
        if entry.status != Status::UpToDate {
            continue;
        }
        let candidate = latest.get(&entry.sha1);
        // Тот же номер версии, но сборка для другой игры (у Simple HUD 4.7.5 — и для 1.21.11, и для 26.4):
        // подходящая сборка — тоже обновление
        let other_build = match (candidate, entry.installed.as_ref()) {
            (Some(c), Some(i)) => {
                c.id != i.id
                    && wrong_game_reason(i, &options.game_version, options.loader).is_some()
                    && wrong_game_reason(c, &options.game_version, options.loader).is_none()
            }
            _ => false,
        };
        if (modrinth::is_newer(candidate, entry.installed.as_ref()) || other_build) && candidate.and_then(|v| v.primary_file()).is_some() {
            entry.latest = candidate.cloned();
            entry.status = Status::UpdateAvailable;
        }
    }
    for (i, pid) in incompatible {
        let name = projects.get(&pid).map(|p| p.title.clone()).unwrap_or(pid);
        entries[i].issues.push(tr!("несовместим с {0}", name));
    }
    for (pid, versions) in &requirements {
        if versions.len() > 1 {
            let name = projects.get(pid).map(|p| p.title.clone()).unwrap_or_else(|| pid.clone());
            for &i in main_of.values() {
                if entries[i].deps.iter().any(|(d, t)| d == pid && t == "required") {
                    entries[i].issues.push(tr!("конфликт версий {0}", name));
                }
            }
        }
    }
    // «Зависимость для: …» у установленных зависимостей
    let mut required_by: HashMap<usize, Vec<String>> = HashMap::new();
    for &i in main_of.values() {
        for (pid, kind) in &entries[i].deps {
            if let Some(&j) = main_of.get(pid).filter(|_| kind == "required" || kind == "optional") {
                required_by.entry(j).or_default().push(entries[i].name.clone());
            }
        }
    }
    for (j, mut names) in required_by {
        names.sort_by_key(|n| n.to_lowercase());
        entries[j].required_by = names;
    }

    // Не нашлись на Modrinth — спрашиваем CurseForge
    if let Some(cf) = cf {
        curseforge_entries(&mut entries, options, cf, cache, &mut missing, &mut report, progress);
    }

    // Нет ни на Modrinth, ни на CurseForge — ищем выпуски на GitHub (по ссылке из jar или указанной вручную)
    if options.content == Content::Mods {
        let mut cache = github::Cache::open(&github::cache_path());
        let warnings = github::apply_to_scan(
            &mut entries,
            client.agent(),
            &mut cache,
            &github::load_links(),
            &options.game_version,
            Some(options.loader.as_str()).filter(|l| !l.is_empty()),
            options.channel.version_types(),
            progress,
        );
        report.warnings.extend(warnings);
    }

    if has_deps {
        add_missing(&mut entries, missing, options.loader);
    }
    if options.content == Content::Mods {
        mark_known_conflicts(&mut entries);
        crate::unused::mark(&mut entries);
        for entry in &mut entries {
            if entry.status != Status::UpToDate || !entry.has_file() {
                continue;
            }
            if let Some(reason) = entry.installed.as_ref().and_then(|v| wrong_game_reason(v, &options.game_version, options.loader)) {
                entry.status = Status::WrongGame;
                entry.reason = Some(reason);
            }
        }
    }

    entries.sort_by_key(|e| (e.name.to_lowercase(), e.file_name.to_lowercase()));
    report.entries = entries;
    Ok(report)
}

/// Основной файл каждого проекта (самый свежий); остальные — дубликаты. Возвращает проект → номер основного.
fn mark_duplicates(entries: &mut [ModEntry]) -> HashMap<String, usize> {
    let mut main_of: HashMap<String, usize> = HashMap::new();
    for (i, entry) in entries.iter().enumerate() {
        let (Some(pid), Some(info)) = (&entry.project_id, &entry.installed) else { continue };
        match main_of.get(pid) {
            Some(&j) if entries[j].installed.as_ref().unwrap().date_published >= info.date_published => {}
            _ => {
                main_of.insert(pid.clone(), i);
            }
        }
    }
    for i in 0..entries.len() {
        let Some(pid) = entries[i].installed.as_ref().map(|v| v.project_id.clone()) else { continue };
        let Some(&main) = main_of.get(&pid) else { continue };
        if main != i {
            entries[i].status = Status::Duplicate;
            entries[i].duplicate_of = Some(entries[main].file_name.clone());
            let name = entries[i].file_name.clone();
            entries[main].duplicates.push(name);
        }
    }
    main_of
}

/// Моды, которых нет на Modrinth, — по отпечатку на CurseForge: установленная версия, страница, иконка,
/// последняя подходящая версия и недостающие обязательные зависимости.
fn curseforge_entries(
    entries: &mut [ModEntry],
    options: &ScanOptions,
    cf: &curseforge::Client,
    cache: Option<&mut ScanCache>,
    missing: &mut Vec<Missing>,
    report: &mut ScanReport,
    progress: &dyn Fn(&str),
) {
    let unknown: Vec<usize> = (0..entries.len()).filter(|&i| entries[i].status == Status::NotFound && entries[i].has_file()).collect();
    if unknown.is_empty() {
        return;
    }
    progress(&tr!("Ищем {0} модов на CurseForge…", unknown.len()));
    // Отпечатки неизменённых файлов — из кэша (MurmurHash2 по всему файлу считается долго)
    let sha1s: Vec<String> = unknown.iter().map(|&i| entries[i].sha1.clone()).collect();
    let known = cache.as_ref().map(|c| c.fingerprints(&sha1s)).unwrap_or_default();
    let mut computed: HashMap<String, u32> = HashMap::new();
    let mut prints: HashMap<u32, usize> = HashMap::new();
    for &i in &unknown {
        let fp = match known.get(&entries[i].sha1) {
            Some(&fp) => Some(fp),
            None => curseforge::file_fingerprint(&entries[i].path).ok().inspect(|&fp| {
                computed.insert(entries[i].sha1.clone(), fp);
            }),
        };
        if let Some(fp) = fp {
            prints.insert(fp, i);
        }
    }
    if let Some(cache) = cache {
        let _ = cache.put_fingerprints(&computed);
    }
    let keys: Vec<u32> = prints.keys().copied().collect();
    let (matches, mods) = match cf.match_fingerprints(&keys).and_then(|m| {
        let ids: Vec<u64> = m.values().map(|(_, id)| *id).collect();
        Ok((m.clone(), cf.mods(&ids)?))
    }) {
        Ok(r) => r,
        Err(e) => {
            report.warnings.push(tr!("CurseForge недоступен: {0}", format!("{:#}", e)));
            return;
        }
    };
    let loader = if options.content == Content::Mods { options.loader.as_str() } else { "" };
    let found: Vec<(usize, Value, Value)> = matches
        .into_iter()
        .filter_map(|(fp, (file, id))| {
            let m = mods.get(&id)?;
            // Удалённые проекты (перезаливы чужих модов) не считаем
            (m.get("isAvailable").and_then(Value::as_bool) != Some(false)).then(|| (prints[&fp], file, m.clone()))
        })
        .collect();
    let newest: Vec<Option<Value>> = parallel_map(&found, 4, |(_, _, m)| {
        let id = m.get("id").and_then(Value::as_u64).unwrap_or(0);
        if options.game_version.is_empty() {
            return None;
        }
        let files = cf.files_for(id, &options.game_version, loader).ok()?;
        curseforge::latest_file(&files, &options.game_version, loader, options.channel).cloned()
    });
    let mut cf_entries: Vec<usize> = Vec::new();
    for ((i, file, m), newest) in found.into_iter().zip(newest) {
        let entry = &mut entries[i];
        let installed = curseforge::to_version(&file, Some(&m));
        entry.project_id = Some(installed.project_id.clone());
        apply_project(entry, &curseforge::to_project(&m));
        if let Some(date) = installed.date_published.get(..10) {
            entry.date = date.to_string();
        }
        entry.status = Status::UpToDate;
        let date = |f: &Value| f.get("fileDate").and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(newest) = newest.filter(|n| n.get("id") != file.get("id") && date(n) > date(&file)) {
            entry.latest = Some(curseforge::to_version(&newest, Some(&m)));
            entry.status = Status::UpdateAvailable;
        }
        let version = entry.latest.as_ref().unwrap_or(&installed).clone();
        entry.deps = version.dependencies.iter().filter_map(|d| Some((d.project_id.clone()?, d.dependency_type.clone()))).collect();
        entry.installed = Some(installed);
        cf_entries.push(i);
    }
    mark_cross_catalog_duplicates(entries, &cf_entries);

    // Обязательные зависимости модов с CurseForge
    if loader.is_empty() {
        return;
    }
    let present: HashSet<String> = entries.iter().filter(|e| e.has_file() && e.project_id.is_some()).filter_map(|e| e.project_id.clone()).collect();
    let mut wanted: Vec<(u64, usize)> = Vec::new();
    for &i in &cf_entries {
        for (pid, kind) in &entries[i].deps {
            if kind == "required" && !present.contains(pid) {
                if let Some(id) = curseforge::mod_id(pid) {
                    wanted.push((id, i));
                }
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    let ids: Vec<u64> = wanted.iter().map(|(id, _)| *id).collect();
    let Ok(dep_mods) = cf.mods(&ids) else { return };
    let available: Vec<(u64, Value)> = dep_mods
        .into_iter()
        .filter(|(_, m)| m.get("isAvailable").and_then(Value::as_bool) != Some(false))
        .collect();
    let newest: Vec<Option<Version>> = parallel_map(&available, 4, |(id, m)| {
        let files = cf.files_for(*id, &options.game_version, loader).ok()?;
        curseforge::latest_file(&files, &options.game_version, loader, options.channel).map(|f| curseforge::to_version(f, Some(m)))
    });
    for ((id, m), latest) in available.into_iter().zip(newest) {
        let pid = curseforge::project_id(id);
        let parents: Vec<usize> = wanted.iter().filter(|(w, _)| *w == id).map(|(_, i)| *i).collect();
        missing.push(Missing { project_id: pid, project: Some(curseforge::to_project(&m)), latest, parents });
    }
}

/// Один и тот же мод из двух каталогов (например, Sodium и с Modrinth, и с CurseForge под другим именем файла) —
/// игра с такими дублями падает. Помечаем обе копии; выключенные не считаются.
fn mark_cross_catalog_duplicates(entries: &mut [ModEntry], cf_entries: &[usize]) {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        if e.has_file() && !e.disabled && e.source() == "Modrinth" && e.installed.is_some() {
            for key in [match_key(e.slug.as_deref().unwrap_or("")), match_key(&e.name)] {
                if !key.is_empty() {
                    by_key.entry(key).or_insert(i);
                }
            }
        }
    }
    for &i in cf_entries {
        if entries[i].disabled {
            continue;
        }
        let keys = [match_key(entries[i].slug.as_deref().unwrap_or("")), match_key(&entries[i].name)];
        let Some(&twin) = keys.iter().find_map(|k| by_key.get(k)) else { continue };
        let twin_file = entries[twin].file_name.clone();
        let file = entries[i].file_name.clone();
        entries[i].duplicate_of = Some(twin_file);
        entries[i].duplicate_source = Some("Modrinth".into());
        entries[twin].duplicates.push(file);
    }
}

/// Недостающие обязательные зависимости — отдельными строками «Не установлен» и пометкой «нужен X» у модов,
/// которым они нужны. Не показываются зависимости, которые на самом деле стоят под другим каталогом или в jar,
/// не опознанном ни в одном каталоге, и зависимости для другого загрузчика.
fn add_missing(entries: &mut Vec<ModEntry>, missing: Vec<Missing>, loader: Loader) {
    let keys: HashSet<String> = entries.iter().filter(|e| e.has_file()).flat_map(entry_keys).collect();
    for m in missing {
        if m.project.is_none() && m.latest.is_none() {
            continue; // Проект удалён или скрыт: ни названия, ни файла — поставить всё равно нечего
        }
        if !catalog::dependency_applies(m.project.as_ref(), loader) {
            continue;
        }
        let (name, slug) = m.project.as_ref().map(|p| (p.title.clone(), p.slug.clone())).unwrap_or_else(|| (m.project_id.clone(), String::new()));
        if [match_key(&slug), match_key(&name)].iter().any(|k| keys.contains(k)) {
            continue;
        }
        let parents: Vec<usize> = m.parents.iter().copied().filter(|&p| !entries[p].disabled).collect();
        if parents.is_empty() {
            continue; // Выключенный мод не загружается — его зависимости не важны
        }
        let mut required_by: Vec<String> = parents.iter().map(|&p| entries[p].name.clone()).collect();
        required_by.sort_by_key(|n| n.to_lowercase());
        required_by.dedup();
        for &p in &parents {
            let issue = tr!("нужен {0}", name);
            if !entries[p].issues.contains(&issue) {
                entries[p].issues.push(issue);
            }
        }
        let mut entry = ModEntry {
            name: name.clone(),
            project_id: Some(m.project_id.clone()),
            status: Status::Required,
            latest: m.latest,
            required_by,
            ..Default::default()
        };
        if let Some(p) = &m.project {
            apply_project(&mut entry, p);
        }
        entries.push(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(games: &[&str], loaders: &[&str]) -> Version {
        Version {
            game_versions: games.iter().map(|s| s.to_string()).collect(),
            loaders: loaders.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn wrong_game_rules() {
        let v = info(&["1.21", "1.21.1", "1.21.11"], &["fabric"]);
        let reason = wrong_game_reason(&v, "26.4", Loader::Fabric).unwrap();
        assert!(reason.contains("1.21.1, 1.21.11…"), "{reason}");
        assert!(wrong_game_reason(&v, "1.21.1", Loader::Fabric).is_none());
        assert!(wrong_game_reason(&v, "1.21.1", Loader::Quilt).is_none(), "Quilt запускает моды Fabric");
        assert!(wrong_game_reason(&v, "1.21.1", Loader::Forge).is_some());
        let forge = info(&["1.20.1"], &["forge"]);
        assert!(wrong_game_reason(&forge, "1.20.1", Loader::NeoForge).is_none());
        let unknown = info(&["1.21.1"], &["datapack"]);
        assert!(wrong_game_reason(&unknown, "1.21.1", Loader::Forge).is_none());
    }

    #[test]
    fn lists_only_mod_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.jar", "a.jar.disabled", "notes.txt", "c.zip"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("folder.jar")).unwrap();
        let names: Vec<String> = list_mod_files(dir.path()).unwrap().iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a.jar.disabled", "b.jar"]);
    }
}
