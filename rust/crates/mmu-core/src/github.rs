//! GitHub Releases — третий источник модов после Modrinth и CurseForge (перенос `github_source.py`).
//!
//! Мод, которого нет в каталогах, связывается с репозиторием:
//! * сам — по ссылке на исходники в метаданных jar, но только если установленный файл действительно есть среди
//!   выпусков (тот же файл по SHA-256, то же имя или версия);
//! * вручную — пользователь один раз указывает репозиторий (ключ мода → «владелец/репо»).
//!
//! Без ключа GitHub даёт 60 запросов в час, поэтому ответы запоминаются (ETag + 6 часов), а ответ «не изменилось»
//! лимит не тратит. Ключ можно задать переменной окружения `GITHUB_TOKEN`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::config;
use crate::hash;
use crate::jar;
use crate::model::{ModEntry, Status};
use crate::modrinth::{Project, Version, VersionFile};

pub const API: &str = "https://api.github.com";
/// project_id мода с GitHub — «gh:владелец/репо»
pub const PREFIX: &str = "gh:";
pub const FRESH_SECONDS: f64 = 6.0 * 3600.0;
const LOADERS: [&str; 4] = ["neoforge", "forge", "fabric", "quilt"];
const SKIP_SUFFIXES: [&str; 5] = ["-sources.jar", "-dev.jar", "-javadoc.jar", "-dev-shadow.jar", "-slim.jar"];

static LOCK: Mutex<()> = Mutex::new(());

/// Лимит запросов исчерпан, а запомненного ответа нет.
#[derive(Debug)]
pub struct RateLimited;

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr!("GitHub: лимит запросов исчерпан, попробуйте через час."))
    }
}

impl std::error::Error for RateLimited {}

// --- Идентификаторы и ссылки ---

pub fn project_id(repo: &str) -> String {
    format!("{PREFIX}{repo}")
}

pub fn is_github(project: &str) -> bool {
    project.starts_with(PREFIX)
}

pub fn repo_of(project: &str) -> &str {
    project.strip_prefix(PREFIX).unwrap_or(project)
}

pub fn page_url(repo: &str) -> String {
    format!("https://github.com/{repo}")
}

/// «https://github.com/owner/repo/releases» или «owner/repo» → «owner/repo».
pub fn parse_repo(text: &str) -> Option<String> {
    let text = text.trim();
    let url = Regex::new(r"github\.com[/:]([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?(?:[/#?]|$)").unwrap();
    let short = Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)$").unwrap();
    let caps = url.captures(text).or_else(|| short.captures(text))?;
    let (owner, repo) = (&caps[1], &caps[2]);
    (!["orgs", "users", "sponsors"].contains(&owner.to_lowercase().as_str())).then(|| format!("{owner}/{repo}"))
}

/// Репозиторий из ссылок метаданных jar (исходники, сайт, баг-трекер).
pub fn repo_from_urls(urls: &[String]) -> Option<String> {
    urls.iter().filter(|u| u.contains("github.com")).find_map(|u| parse_repo(u))
}

/// Ключ ручной связи: id мода из метаданных, а без него — имя файла без версии (у новой версии оно то же).
pub fn link_key(file_name: &str, mod_id: &str) -> String {
    if !mod_id.is_empty() {
        return format!("id:{}", mod_id.to_lowercase());
    }
    let lower = jar::enabled_name(file_name).to_lowercase();
    let split = Regex::new(r"[-_+ ]v?\d").unwrap();
    let stem = split.find(&lower).map(|m| &lower[..m.start()]).unwrap_or(&lower);
    format!("file:{}", stem.chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).collect::<String>())
}

/// Ключ ручной связи для мода из списка.
pub fn entry_link_key(entry: &ModEntry) -> String {
    link_key(&entry.file_name, entry.mod_ids.first().map(String::as_str).unwrap_or(""))
}

pub fn links_path() -> PathBuf {
    config::data_dir().join(config::GITHUB_LINKS)
}

pub fn cache_path() -> PathBuf {
    config::cache_dir().join("github_cache.json")
}

pub fn load_links_from(path: &Path) -> BTreeMap<String, String> {
    let Ok(raw) = fs::read(path) else { return BTreeMap::new() };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&raw) else { return BTreeMap::new() };
    map.into_iter().map(|(k, v)| (k, v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect()
}

pub fn load_links() -> BTreeMap<String, String> {
    load_links_from(&links_path())
}

/// Связывает мод с репозиторием (None — убирает связь, «» — «не с GitHub»: не искать автоматически).
pub fn set_link_in(path: &Path, key: &str, repo: Option<&str>) -> Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut links = load_links_from(path);
    match repo {
        None => {
            links.remove(key);
        }
        Some(repo) => {
            links.insert(key.to_string(), repo.to_string());
        }
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_string_pretty(&links)?)?;
    fs::rename(&temp, path).with_context(|| tr!("не сохраняется {0}", path.display()))
}

pub fn set_link(key: &str, repo: Option<&str>) -> Result<()> {
    set_link_in(&links_path(), key, repo)
}

// --- Запросы с кэшем ---

/// Ответ на запрос: код, ETag, «лимит исчерпан» и тело (только для 200).
pub struct Reply {
    pub status: u16,
    pub etag: String,
    pub rate_limited: bool,
    pub body: Option<Value>,
}

/// Откуда берутся ответы: сеть или (в тестах) заготовки.
pub trait Fetch: Sync {
    fn fetch(&self, url: &str, etag: Option<&str>) -> Result<Reply>;
}

impl Fetch for ureq::Agent {
    fn fetch(&self, url: &str, etag: Option<&str>) -> Result<Reply> {
        let mut request =
            self.get(url).set("Accept", "application/vnd.github+json").set("X-GitHub-Api-Version", "2022-11-28");
        if let Ok(token) = std::env::var("GITHUB_TOKEN") {
            if !token.is_empty() {
                request = request.set("Authorization", &format!("Bearer {token}"));
            }
        }
        if let Some(etag) = etag.filter(|e| !e.is_empty()) {
            request = request.set("If-None-Match", etag);
        }
        let response = match request.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(e).context(tr!("GitHub не ответил")),
        };
        let status = response.status();
        let etag = response.header("ETag").unwrap_or("").to_string();
        let rate_limited = response.header("X-RateLimit-Remaining") == Some("0");
        let body = if status == 200 { Some(response.into_json::<Value>().context(tr!("ответ GitHub"))?) } else { None };
        Ok(Reply { status, etag, rate_limited, body })
    }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Запомненные ответы: адрес → {time, etag, data} (тот же формат, что у Python-версии).
pub struct Cache {
    path: PathBuf,
    items: Map<String, Value>,
    pub fresh_seconds: f64,
}

impl Cache {
    pub fn open(path: &Path) -> Cache {
        let items = fs::read(path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        Cache { path: path.to_path_buf(), items, fresh_seconds: FRESH_SECONDS }
    }

    pub fn save(&self) {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let temp = self.path.with_extension("json.tmp");
        if fs::write(&temp, Value::Object(self.items.clone()).to_string()).is_ok() {
            let _ = fs::rename(&temp, &self.path);
        }
    }

    /// GET с запоминанием: свежий ответ — из кэша; иначе запрос с If-None-Match (304 лимит не тратит).
    pub fn get(&mut self, fetch: &dyn Fetch, url: &str) -> Result<Value> {
        let cached = self.items.get(url).cloned();
        let time = cached.as_ref().and_then(|c| c.get("time")).and_then(Value::as_f64).unwrap_or(0.0);
        if let Some(c) = &cached {
            if now() - time < self.fresh_seconds {
                return Ok(c.get("data").cloned().unwrap_or(Value::Null));
            }
        }
        let etag = cached.as_ref().and_then(|c| c.get("etag")).and_then(Value::as_str).map(str::to_string);
        let reply = fetch.fetch(url, etag.as_deref())?;
        if reply.status == 304 {
            if let Some(mut c) = cached {
                c["time"] = json!(now());
                let data = c.get("data").cloned().unwrap_or(Value::Null);
                self.items.insert(url.to_string(), c);
                return Ok(data);
            }
        }
        if (reply.status == 403 || reply.status == 429) && reply.rate_limited {
            return match cached {
                Some(c) => Ok(c.get("data").cloned().unwrap_or(Value::Null)),
                None => Err(RateLimited.into()),
            };
        }
        let data = match reply.status {
            404 => Value::Null,
            200 => reply.body.unwrap_or(Value::Null),
            code => bail!(tr!("GitHub ответил {0} на {1}", code, url)),
        };
        self.items.insert(url.to_string(), json!({"time": now(), "etag": reply.etag, "data": data.clone()}));
        Ok(data)
    }
}

/// Выпуски репозитория (новые первыми), без черновиков; пусто — репозитория нет.
pub fn releases(fetch: &dyn Fetch, cache: &mut Cache, repo: &str) -> Result<Vec<Value>> {
    let data = cache.get(fetch, &format!("{API}/repos/{repo}/releases?per_page=100"))?;
    let mut items: Vec<Value> = data
        .as_array()
        .map(|a| a.iter().filter(|r| r.is_object() && r.get("draft") != Some(&Value::Bool(true))).cloned().collect())
        .unwrap_or_default();
    items.sort_by(|a, b| published(b).cmp(published(a)));
    Ok(items)
}

fn published(release: &Value) -> &str {
    release.get("published_at").and_then(Value::as_str).unwrap_or("")
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

// --- Выбор файла выпуска ---

fn loaders_in(text: &str) -> BTreeSet<&'static str> {
    let lower = text.to_lowercase();
    let words: BTreeSet<&str> = lower.split(|c: char| !c.is_ascii_lowercase()).filter(|w| !w.is_empty()).collect();
    LOADERS.iter().copied().filter(|l| words.contains(l)).collect()
}

/// Версии Minecraft в тексте: 1.7–1.99(.x) или новая нумерация (26.1 и дальше, по году выпуска).
/// Повторяет регулярное выражение Python-версии (с просмотром назад и вперёд, которого нет у `regex`).
pub fn game_versions_in(text: &str) -> BTreeSet<String> {
    let b = text.as_bytes();
    let digit = |k: usize| b.get(k).is_some_and(u8::is_ascii_digit);
    let at = |k: usize| b.get(k).copied().unwrap_or(0);
    // Варианты конца совпадения в порядке перебора (жадно), первый без цифры следом — ответ
    let patches = |end: usize| -> Vec<usize> {
        let mut out = Vec::new();
        if at(end) == b'.' && digit(end + 1) {
            if digit(end + 2) {
                out.push(end + 3);
            }
            out.push(end + 2);
        }
        out.push(end);
        out
    };
    let match_at = |i: usize| -> Option<usize> {
        let mut ends = Vec::new();
        if at(i) == b'1' && at(i + 1) == b'.' {
            if (b'7'..=b'9').contains(&at(i + 2)) {
                ends.extend(patches(i + 3));
            }
            if (b'1'..=b'9').contains(&at(i + 2)) && digit(i + 3) {
                ends.extend(patches(i + 4));
            }
        }
        let new_style = (at(i) == b'2' && (b'6'..=b'9').contains(&at(i + 1))) || ((b'3'..=b'9').contains(&at(i)) && digit(i + 1));
        if new_style && at(i + 2) == b'.' && digit(i + 3) {
            let mut mids = Vec::new();
            if digit(i + 4) {
                mids.push(i + 5);
            }
            mids.push(i + 4);
            for mid in mids {
                ends.extend(patches(mid));
            }
        }
        ends.into_iter().find(|&end| !digit(end))
    };
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < b.len() {
        let free = i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.');
        if free {
            if let Some(end) = match_at(i) {
                out.insert(text[i..end].to_string());
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Подходит ли файл выпуска к сборке: загрузчик и версия игры — по имени файла и названию выпуска.
pub fn asset_fits(
    name: &str,
    release_text: &str,
    game_version: &str,
    loader: Option<&str>,
    installed_name: &str,
    installed_versions: &BTreeSet<String>,
) -> bool {
    let lower = name.to_lowercase();
    if !lower.ends_with(".jar") || SKIP_SUFFIXES.iter().any(|s| lower.ends_with(s)) {
        return false;
    }
    let named = loaders_in(name);
    if let Some(loader) = loader.filter(|l| !l.is_empty()) {
        let accepted: &[&str] = if loader == "quilt" { &["quilt", "fabric"] } else { &[loader] };
        if !named.is_empty() && !named.iter().any(|n| accepted.contains(n)) {
            return false;
        }
    }
    if game_version.is_empty() {
        return true;
    }
    let text = format!("{name} {release_text}").to_lowercase();
    let mentioned = game_versions_in(&text);
    if mentioned.contains(game_version) {
        return true;
    }
    let family = if game_version.matches('.').count() >= 2 { game_version.rsplit_once('.').unwrap().0 } else { game_version };
    let pattern = format!("{family}.x");
    let bytes = text.as_bytes();
    if text.match_indices(&pattern).any(|(i, _)| i == 0 || !(bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.')) {
        return true; // «для 1.21.x»
    }
    if !mentioned.is_empty() && mentioned.is_subset(installed_versions) {
        return true; // Так же подписан выпуск, который стоит сейчас («для 1.21»)
    }
    if !mentioned.is_empty() {
        return false; // Названа другая версия Minecraft — файл для неё
    }
    // Версий нигде нет: подходит, если и установленный файл версию игры не называл (мод для одной версии)
    !game_versions_in(installed_name).contains(game_version)
}

fn release_text(release: &Value) -> String {
    format!("{} {}", str_of(release, "tag_name"), str_of(release, "name"))
}

pub fn best_asset<'a>(
    release: &'a Value,
    game_version: &str,
    loader: Option<&str>,
    installed_name: &str,
    installed_versions: &BTreeSet<String>,
) -> Option<&'a Value> {
    let text = release_text(release);
    let assets = release.get("assets").and_then(Value::as_array)?;
    assets
        .iter()
        .filter(|a| asset_fits(str_of(a, "name"), &text, game_version, loader, installed_name, installed_versions))
        .min_by_key(|a| {
            let name = str_of(a, "name");
            let has_loader = loader.is_none_or(|l| loaders_in(name).contains(l));
            (!has_loader, !game_versions_in(name).contains(game_version), name.len())
        })
}

fn norm(version: &str) -> String {
    let lower = version.trim().to_lowercase();
    let re = Regex::new(r"^(?:v|version|release)[-_ ]?").unwrap();
    re.replace(&lower, "").into_owned()
}

/// Выпуск GitHub как версия Modrinth: остальная программа работает с ним как с обычной версией.
pub fn to_version(repo: &str, release: &Value, asset: &Value) -> Version {
    let mut hashes = HashMap::new();
    if let Some(sha) = str_of(asset, "digest").strip_prefix("sha256:") {
        hashes.insert("sha256".to_string(), sha.to_string());
    }
    let name = str_of(asset, "name");
    let tag = str_of(release, "tag_name");
    Version {
        id: format!("gh-release:{}:{}", release.get("id").unwrap_or(&Value::Null), asset.get("id").unwrap_or(&Value::Null)),
        project_id: project_id(repo),
        version_number: if tag.is_empty() { str_of(release, "name").to_string() } else { tag.to_string() },
        version_type: if release.get("prerelease") == Some(&Value::Bool(true)) { "beta" } else { "release" }.into(),
        date_published: published(release).to_string(),
        game_versions: game_versions_in(&format!("{name} {}", str_of(release, "name"))).into_iter().collect(),
        loaders: loaders_in(name).into_iter().map(str::to_string).collect(),
        files: vec![VersionFile {
            url: str_of(asset, "browser_download_url").to_string(),
            filename: name.to_string(),
            primary: true,
            size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
            hashes,
            manual_url: String::new(),
        }],
        dependencies: Vec::new(),
    }
}

pub fn versions_for(
    repo: &str,
    items: &[Value],
    game_version: &str,
    loader: Option<&str>,
    installed_name: &str,
    installed_versions: &BTreeSet<String>,
) -> Vec<Version> {
    items
        .iter()
        .filter_map(|r| best_asset(r, game_version, loader, installed_name, installed_versions).map(|a| to_version(repo, r, a)))
        .collect()
}

/// (выпуск, файл), из которого установлен мод: по SHA-256, имени файла или номеру версии.
pub fn find_installed<'a>(items: &'a [Value], path: &Path, version: &str) -> Option<(&'a Value, &'a Value)> {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = jar::enabled_name(&file_name);
    let mut digest: Option<String> = None;
    for release in items {
        for asset in release.get("assets").and_then(Value::as_array).into_iter().flatten() {
            if let Some(sha) = str_of(asset, "digest").strip_prefix("sha256:") {
                if digest.is_none() {
                    digest = Some(hash::sha256(path).unwrap_or_default());
                }
                if digest.as_deref().is_some_and(|d| !d.is_empty() && d.eq_ignore_ascii_case(sha)) {
                    return Some((release, asset));
                }
            }
            if str_of(asset, "name") == name {
                return Some((release, asset));
            }
        }
    }
    let wanted = norm(version);
    if wanted.is_empty() {
        return None;
    }
    let base = |v: &str| v.split('+').next().unwrap_or("").to_string();
    for release in items {
        let tag = norm(str_of(release, "tag_name"));
        if !tag.is_empty() && (tag == wanted || base(&wanted) == base(&tag)) {
            let jar = release
                .get("assets")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|a| str_of(a, "name").to_lowercase().ends_with(".jar")));
            if let Some(asset) = jar {
                return Some((release, asset));
            }
        }
    }
    None
}

// --- Для сканера ---

/// Моды, которых нет ни на Modrinth, ни на CurseForge: ищет их выпуски на GitHub и дополняет записи.
/// Возвращает предупреждения (лимит запросов и т. п.).
#[allow(clippy::too_many_arguments)]
pub fn apply_to_scan(
    entries: &mut [ModEntry],
    fetch: &dyn Fetch,
    cache: &mut Cache,
    links: &BTreeMap<String, String>,
    game_version: &str,
    loader: Option<&str>,
    version_types: &[&str],
    progress: &dyn Fn(&str),
) -> Vec<String> {
    let mut candidates: Vec<(usize, String, bool)> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        if entry.status != Status::NotFound || !entry.has_file() || !entry.file_name.to_lowercase().contains(".jar") {
            continue;
        }
        let manual = links.get(&entry_link_key(entry));
        if manual.is_some_and(String::is_empty) {
            continue; // Пользователь сказал «не с GitHub»
        }
        if let Some(repo) = manual.cloned().or_else(|| repo_from_urls(&entry.jar_urls)) {
            candidates.push((i, repo, manual.is_some()));
        }
    }
    let mut warnings = Vec::new();
    if candidates.is_empty() {
        return warnings;
    }
    progress(&tr!("Ищем {0} модов на GitHub…", candidates.len()));
    for (i, repo, manual) in candidates {
        let items = match releases(fetch, cache, &repo) {
            Ok(items) => items,
            Err(e) if e.is::<RateLimited>() => {
                warnings.push(e.to_string());
                break;
            }
            Err(e) => {
                warnings.push(tr!("GitHub: выпуски {0} не получены: {1}", repo, format!("{:#}", e)));
                continue;
            }
        };
        let allowed: Vec<Value> = items
            .iter()
            .filter(|r| {
                let kind = if r.get("prerelease") == Some(&Value::Bool(true)) { "beta" } else { "release" };
                version_types.is_empty() || version_types.contains(&kind)
            })
            .cloned()
            .collect();
        let entry = &mut entries[i];
        let installed = find_installed(&items, &entry.path, &entry.local_version);
        if installed.is_none() && !manual {
            continue; // Ссылка из метаданных не подтвердилась — это не тот репозиторий
        }
        let name = jar::enabled_name(&entry.file_name).to_string();
        let owner = repo.split('/').next().unwrap_or("");
        entry.project_id = Some(project_id(&repo));
        entry.web_url = Some(page_url(&repo));
        entry.icon_url = Some(format!("https://github.com/{owner}.png"));
        entry.slug = repo.split('/').nth(1).map(str::to_lowercase);
        entry.status = Status::UpToDate;
        let mut newer = allowed;
        let mut installed_versions = BTreeSet::new();
        if let Some((release, asset)) = installed {
            let version = to_version(&repo, release, asset);
            if let Some(date) = version.date_published.get(..10) {
                entry.date = date.to_string();
            }
            entry.installed = Some(version);
            let since = published(release);
            newer.retain(|r| published(r) > since);
            installed_versions = game_versions_in(&format!("{} {}", str_of(asset, "name"), release_text(release)));
        }
        let latest = versions_for(&repo, &newer, game_version, loader, &name, &installed_versions).into_iter().next();
        if let Some(latest) = latest {
            let file = latest.primary_file().map(|f| f.filename.clone()).unwrap_or_default();
            let local = if entry.local_version.is_empty() { "-" } else { entry.local_version.as_str() };
            let same = file == name || norm(&latest.version_number) == norm(local);
            if !same && latest.primary_file().is_some_and(|f| !f.url.is_empty()) {
                entry.latest = Some(latest);
                entry.status = Status::UpdateAvailable;
            }
        }
    }
    cache.save();
    warnings
}

// --- Для каталога: версии и проект в формате Modrinth ---

pub fn project_versions(fetch: &dyn Fetch, project: &str, game_version: &str, loaders: &[&str]) -> Result<Vec<Version>> {
    let repo = repo_of(project);
    let loader = loaders.iter().copied().find(|l| LOADERS.contains(l));
    let mut cache = Cache::open(&cache_path());
    let items = releases(fetch, &mut cache, repo)?;
    cache.save();
    Ok(versions_for(repo, &items, game_version, loader, "", &BTreeSet::new()))
}

pub fn project(project: &str) -> Project {
    let repo = repo_of(project);
    let title = repo.rsplit('/').next().unwrap_or(repo);
    Project {
        id: project.to_string(),
        slug: title.to_lowercase(),
        title: title.to_string(),
        icon_url: Some(format!("https://github.com/{}.png", repo.split('/').next().unwrap_or(""))),
        project_type: "mod".into(),
        page_url: page_url(repo),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn release(rid: u64, tag: &str, date: &str, assets: &[&str], prerelease: bool) -> Value {
        let assets: Vec<Value> = assets
            .iter()
            .enumerate()
            .map(|(i, a)| json!({"id": rid * 10 + i as u64, "name": a, "size": 10, "browser_download_url": format!("https://github.com/dl/{a}")}))
            .collect();
        json!({"id": rid, "tag_name": tag, "name": "", "published_at": date, "prerelease": prerelease, "draft": false, "assets": assets})
    }

    fn releases_json() -> Value {
        json!([
            release(4, "v2.1.0", "2026-05-01", &["coolmod-fabric-2.1.0+mc1.21.4.jar"], false),
            release(3, "v2.0.1", "2026-04-01", &["coolmod-fabric-2.0.1+mc1.21.1.jar", "coolmod-neoforge-2.0.1+mc1.21.1.jar", "coolmod-fabric-2.0.1+mc1.21.1-sources.jar"], false),
            release(2, "v2.0.1-beta", "2026-03-15", &["coolmod-fabric-2.0.1-beta+mc1.21.1.jar"], true),
            release(1, "v2.0.0", "2026-03-01", &["coolmod-fabric-2.0.0+mc1.21.1.jar"], false),
        ])
    }

    struct Fake {
        data: Value,
        calls: Mutex<Vec<Option<String>>>,
        limited: bool,
    }

    impl Fetch for Fake {
        fn fetch(&self, _url: &str, etag: Option<&str>) -> Result<Reply> {
            self.calls.lock().unwrap().push(etag.map(str::to_string));
            if self.limited {
                return Ok(Reply { status: 403, etag: String::new(), rate_limited: true, body: None });
            }
            if etag == Some("\"v1\"") {
                return Ok(Reply { status: 304, etag: String::new(), rate_limited: false, body: None });
            }
            Ok(Reply { status: 200, etag: "\"v1\"".into(), rate_limited: false, body: Some(self.data.clone()) })
        }
    }

    fn fake() -> Fake {
        Fake { data: releases_json(), calls: Mutex::new(Vec::new()), limited: false }
    }

    static JAR: AtomicUsize = AtomicUsize::new(0);

    fn make_entry(dir: &Path, file: &str, sources: &str, version: &str) -> ModEntry {
        let path = dir.join(file);
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        zip.start_file::<_, ()>("fabric.mod.json", Default::default()).unwrap();
        let meta = json!({"id": "coolmod", "name": "Cool Mod", "version": version, "description": "Very cool", "contact": {"sources": sources}, "n": JAR.fetch_add(1, Ordering::SeqCst)});
        zip.write_all(meta.to_string().as_bytes()).unwrap();
        zip.finish().unwrap();
        let meta = jar::read_meta(&path);
        ModEntry {
            file_name: file.into(),
            name: meta.name,
            local_version: meta.version,
            mod_ids: meta.ids,
            jar_urls: meta.urls,
            status: Status::NotFound,
            path,
            ..Default::default()
        }
    }

    fn scan(entry: &ModEntry, fetch: &dyn Fetch, links: &BTreeMap<String, String>, types: &[&str], dir: &Path) -> ModEntry {
        let mut entries = vec![entry.clone()];
        let mut cache = Cache::open(&dir.join("cache.json"));
        apply_to_scan(&mut entries, fetch, &mut cache, links, "1.21.1", Some("fabric"), types, &|_| {});
        entries.remove(0)
    }

    #[test]
    fn parse_repo_and_keys() {
        assert_eq!(parse_repo("https://github.com/CaffeineMC/lithium-fabric/issues").as_deref(), Some("CaffeineMC/lithium-fabric"));
        assert_eq!(parse_repo("git@github.com:Owner/Repo.git").as_deref(), Some("Owner/Repo"));
        assert_eq!(parse_repo("Owner/Repo").as_deref(), Some("Owner/Repo"));
        assert_eq!(parse_repo("https://modrinth.com/mod/sodium"), None);
        assert_eq!(parse_repo("https://github.com/orgs/Foo"), None);
        assert_eq!(link_key("cool-mod-2.0.jar", ""), "file:coolmod");
        assert_eq!(link_key("cool-mod-2.1.jar.disabled", ""), "file:coolmod");
        assert_eq!(link_key("x.jar", "CoolMod"), "id:coolmod");
    }

    #[test]
    fn game_versions() {
        let v = |t: &str| game_versions_in(t).into_iter().collect::<Vec<_>>();
        assert_eq!(v("coolmod-fabric-2.0.1+mc1.21.1.jar"), ["1.21.1"]);
        assert_eq!(v("mod-1.75.jar"), ["1.75"]);
        assert_eq!(v("for 26.1 and 1.20"), ["1.20", "26.1"]);
        assert_eq!(v("v2.0.1"), Vec::<String>::new());
        assert_eq!(v("1.21.123"), ["1.21"]);
        assert_eq!(v("mod-11.0.5"), Vec::<String>::new());
    }

    #[test]
    fn asset_fits_cases() {
        let none = BTreeSet::new();
        let fits = |n: &str, t: &str, l: &str| asset_fits(n, t, "1.21.1", Some(l), "", &none);
        assert!(fits("coolmod-fabric-2.0.1+mc1.21.1.jar", "", "fabric"));
        assert!(!fits("coolmod-neoforge-2.0.1+mc1.21.1.jar", "", "fabric"));
        assert!(fits("coolmod-fabric-2.0.1.jar", "", "quilt"));
        assert!(!fits("coolmod-fabric-2.1.0+mc1.21.4.jar", "", "fabric"));
        assert!(!fits("coolmod-fabric-2.0.1+mc1.21.1-sources.jar", "", "fabric"));
        assert!(fits("modmenu-11.0.5.jar", "v11.0.5 for 1.21.x", "fabric"));
        assert!(!fits("modmenu-18.0.2.jar", "v18.0.2 for 26.1", "fabric"));
        let installed: BTreeSet<String> = ["1.21".to_string()].into();
        assert!(asset_fits("modmenu-11.0.5.jar", "v11.0.5 for 1.21", "1.21.1", Some("fabric"), "", &installed));
        assert!(fits("tool-3.2.jar", "Release 3.2", "fabric"));
        assert!(!asset_fits("tool-3.2.jar", "Release 3.2", "1.21.1", Some("fabric"), "tool-3.1-1.21.1.jar", &none));
    }

    #[test]
    fn auto_link_and_update() {
        let dir = tempfile::tempdir().unwrap();
        let local = make_entry(dir.path(), "coolmod-fabric-2.0.0+mc1.21.1.jar", "https://github.com/Author/CoolMod", "2.0.0");
        let links = BTreeMap::new();
        let entry = scan(&local, &fake(), &links, &["release"], dir.path());
        assert_eq!(entry.project_id.as_deref(), Some("gh:Author/CoolMod"));
        assert_eq!(entry.source(), "GitHub");
        assert_eq!(entry.installed.as_ref().unwrap().version_number, "v2.0.0");
        assert_eq!(entry.status, Status::UpdateAvailable);
        assert_eq!(entry.new_version(), Some("v2.0.1"));
        assert_eq!(entry.latest.as_ref().unwrap().files[0].filename, "coolmod-fabric-2.0.1+mc1.21.1.jar");
        let beta = scan(&local, &fake(), &links, &["release", "beta"], dir.path());
        assert_eq!(beta.new_version(), Some("v2.0.1"));
    }

    #[test]
    fn unconfirmed_link_ignored_and_manual_link() {
        let dir = tempfile::tempdir().unwrap();
        let renamed = make_entry(dir.path(), "renamed-mod.jar", "https://github.com/Author/CoolMod", "9.9.9");
        assert_eq!(scan(&renamed, &fake(), &BTreeMap::new(), &["release"], dir.path()).status, Status::NotFound);

        let custom = make_entry(dir.path(), "custom-build.jar", "", "9.9.9");
        assert_eq!(scan(&custom, &fake(), &BTreeMap::new(), &["release"], dir.path()).status, Status::NotFound);
        let links_file = dir.path().join("links.json");
        let key = entry_link_key(&custom);
        assert_eq!(key, "id:coolmod");
        set_link_in(&links_file, &key, Some("Author/CoolMod")).unwrap();
        let entry = scan(&custom, &fake(), &load_links_from(&links_file), &["release"], dir.path());
        assert_eq!(entry.new_version(), Some("v2.0.1"));
        assert!(entry.installed.is_none());
        set_link_in(&links_file, &key, Some("")).unwrap(); // «Отвязать»: и по метаданным больше не искать
        let again = make_entry(dir.path(), "custom-build.jar", "https://github.com/Author/CoolMod", "2.0.0");
        assert_eq!(scan(&again, &fake(), &load_links_from(&links_file), &["release"], dir.path()).status, Status::NotFound);
    }

    #[test]
    fn cache_etag_and_rate_limit() {
        let dir = tempfile::tempdir().unwrap();
        let fetch = fake();
        let mut cache = Cache::open(&dir.path().join("cache.json"));
        assert_eq!(releases(&fetch, &mut cache, "Author/CoolMod").unwrap().len(), 4);
        releases(&fetch, &mut cache, "Author/CoolMod").unwrap();
        assert_eq!(*fetch.calls.lock().unwrap(), vec![None]);
        cache.fresh_seconds = -1.0;
        releases(&fetch, &mut cache, "Author/CoolMod").unwrap();
        assert_eq!(*fetch.calls.lock().unwrap(), vec![None, Some("\"v1\"".to_string())]);

        let limited = Fake { limited: true, ..fake() };
        assert_eq!(releases(&limited, &mut cache, "Author/CoolMod").unwrap().len(), 4);
        let err = releases(&limited, &mut cache, "Other/Repo").unwrap_err();
        assert!(err.is::<RateLimited>());
    }
}
