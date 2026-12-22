//! CurseForge API — второй источник модов после Modrinth (перенос `curseforge.py`).
//!
//! Мод узнаётся по отпечатку файла (MurmurHash2 от содержимого без пробельных символов) — как в официальном
//! приложении CurseForge. Ключ API берётся из переменной окружения CURSEFORGE_API_KEY при запуске, иначе —
//! встроенный при сборке (секрет GitHub в rust.yml); в git ключа нет. Без ключа CurseForge просто не используется.
//!
//! Ответы переводятся в типы Modrinth ([`Version`], [`Project`], [`SearchHit`]) — остальная программа работает
//! с модами CurseForge как с обычными. id проекта — «cf:238222», чтобы не путать с id Modrinth.
//! Если автор запретил скачивание сторонними программами, у файла нет адреса, а `manual_url` — страница файла.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::model::Channel;
use crate::modrinth::{Dependency, Project, SearchHit, SearchQuery, SearchResult, Version, VersionFile};

pub const API: &str = "https://api.curseforge.com/v1";
pub const GAME_MINECRAFT: u64 = 432;
pub const CLASS_MODS: u64 = 6;
pub const CLASS_MODPACKS: u64 = 4471;
pub const ID_PREFIX: &str = "cf:";
/// CurseForge не отдаёт результаты дальше 10 000-го
pub const MAX_RESULTS: u64 = 10_000;
const RELEASE: u64 = 1;
const BETA: u64 = 2;
const ALPHA: u64 = 3;
const HASH_SHA1: u64 = 1;
const FILES_CHUNK: usize = 500;

/// Ключ API: переменная окружения (пустая выключает CurseForge — так в тестах), иначе встроенный при сборке.
pub fn api_key() -> String {
    match std::env::var("CURSEFORGE_API_KEY") {
        Ok(key) => key.trim().to_string(),
        Err(_) => option_env!("CURSEFORGE_API_KEY").unwrap_or("").trim().to_string(),
    }
}

pub fn available() -> bool {
    !api_key().is_empty()
}

/// Тип загрузчика в CurseForge.
pub fn loader_type(loader: &str) -> Option<u64> {
    match loader {
        "forge" => Some(1),
        "fabric" => Some(4),
        "quilt" => Some(5),
        "neoforge" => Some(6),
        _ => None,
    }
}

fn loader_by_type(code: u64) -> Option<&'static str> {
    ["forge", "fabric", "quilt", "neoforge"].into_iter().find(|l| loader_type(l) == Some(code))
}

/// Отпечаток CurseForge: MurmurHash2 (seed 1) от байтов файла без табуляций, переводов строк и пробелов.
pub fn fingerprint(data: &[u8]) -> u32 {
    let data: Vec<u8> = data.iter().copied().filter(|b| !matches!(b, b'\t' | b'\n' | b'\r' | b' ')).collect();
    const M: u32 = 0x5BD1_E995;
    let len = data.len();
    let mut h: u32 = 1 ^ (len as u32);
    let body = len - len % 4;
    for chunk in data[..body].as_chunks::<4>().0 {
        let mut k = u32::from_le_bytes(*chunk);
        k = k.wrapping_mul(M);
        k ^= k >> 24;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M) ^ k;
    }
    let tail = &data[body..];
    if tail.len() == 3 {
        h ^= (tail[2] as u32) << 16;
    }
    if tail.len() >= 2 {
        h ^= (tail[1] as u32) << 8;
    }
    if !tail.is_empty() {
        h ^= tail[0] as u32;
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;
    h
}

pub fn file_fingerprint(path: &Path) -> Result<u32> {
    Ok(fingerprint(&std::fs::read(path).with_context(|| tr!("не читается {0}", path.display()))?))
}

pub fn project_id(mod_id: u64) -> String {
    format!("{ID_PREFIX}{mod_id}")
}

pub fn mod_id(project: &str) -> Option<u64> {
    project.strip_prefix(ID_PREFIX)?.parse().ok()
}

pub fn is_curseforge(project: &str) -> bool {
    project.starts_with(ID_PREFIX)
}

// --- Разбор ответов ---

fn u(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub fn file_sha1(file: &Value) -> Option<String> {
    list(file, "hashes").iter().find(|h| u(h, "algo") == HASH_SHA1).map(|h| s(h, "value").to_string())
}

/// Канал обновлений программы → типы файлов CurseForge.
pub fn allowed_types(channel: Channel) -> &'static [u64] {
    match channel {
        Channel::Release => &[RELEASE],
        Channel::Beta => &[RELEASE, BETA],
        Channel::Alpha => &[RELEASE, BETA, ALPHA],
    }
}

/// Файл подходит к сборке: та же версия игры и загрузчик (у мультизагрузочных — один из).
/// Пустой `loader` — шейдеры и ресурспаки, загрузчик не важен.
pub fn fits(file: &Value, game_version: &str, loader: &str) -> bool {
    let versions: BTreeSet<String> =
        list(file, "gameVersions").iter().filter_map(Value::as_str).map(str::to_lowercase).collect();
    if !crate::compat::fits_game(game_version, &versions.iter().collect::<Vec<_>>()) {
        return false;
    }
    let loaders: Vec<&str> =
        ["forge", "fabric", "quilt", "neoforge"].into_iter().filter(|l| versions.contains(*l)).collect();
    loader.is_empty() || loaders.is_empty() || loaders.contains(&loader) || (loader == "quilt" && loaders.contains(&"fabric"))
}

/// Новейший подходящий файл (`files` уже отсортированы — новые первыми).
pub fn latest_file<'a>(files: &'a [Value], game_version: &str, loader: &str, channel: Channel) -> Option<&'a Value> {
    let types = allowed_types(channel);
    files.iter().find(|f| {
        types.contains(&u(f, "releaseType"))
            && fits(f, game_version, loader)
            && f.get("isAvailable").and_then(Value::as_bool).unwrap_or(true)
    })
}

pub fn page_url(m: &Value) -> String {
    m.get("links").map(|l| s(l, "websiteUrl").to_string()).unwrap_or_default()
}

pub fn allows_distribution(m: &Value) -> bool {
    m.get("allowModDistribution").and_then(Value::as_bool) != Some(false)
}

fn file_page(m: Option<&Value>, file: &Value) -> String {
    let base = m.map(page_url).unwrap_or_default();
    let id = u(file, "id");
    if !base.is_empty() && id != 0 {
        format!("{base}/files/{id}")
    } else {
        base
    }
}

/// Файл CurseForge как версия Modrinth. Если автор запретил скачивание, адреса нет, а `manual_url` — страница файла.
pub fn to_version(file: &Value, m: Option<&Value>) -> Version {
    let names: Vec<&str> = list(file, "gameVersions").iter().filter_map(Value::as_str).collect();
    let allowed = m.map(allows_distribution).unwrap_or(true);
    let url = if allowed { s(file, "downloadUrl").to_string() } else { String::new() };
    let release = match u(file, "releaseType") {
        BETA => "beta",
        ALPHA => "alpha",
        _ => "release",
    };
    let mut hashes = HashMap::new();
    if let Some(sha1) = file_sha1(file) {
        hashes.insert("sha1".to_string(), sha1);
    }
    let display = s(file, "displayName");
    Version {
        id: format!("cf-file:{}", u(file, "id")),
        project_id: project_id(u(file, "modId")),
        version_number: if display.is_empty() { s(file, "fileName").to_string() } else { display.to_string() },
        version_type: release.to_string(),
        date_published: s(file, "fileDate").to_string(),
        game_versions: names.iter().filter(|v| v.starts_with(|c: char| c.is_ascii_digit())).map(|v| v.to_string()).collect(),
        loaders: names.iter().map(|v| v.to_lowercase()).filter(|v| loader_type(v).is_some()).collect(),
        files: vec![VersionFile {
            manual_url: if url.is_empty() { file_page(m, file) } else { String::new() },
            url,
            filename: s(file, "fileName").to_string(),
            primary: true,
            size: u(file, "fileLength"),
            hashes,
        }],
        dependencies: list(file, "dependencies")
            .iter()
            .filter(|d| u(d, "modId") != 0)
            .map(|d| Dependency {
                project_id: Some(project_id(u(d, "modId"))),
                version_id: None,
                // relationType: 1 — встроена, 2 — необязательная, 3 — обязательная, 4 — инструмент, 5 — несовместима, 6 — включена
                dependency_type: match u(d, "relationType") {
                    1 | 6 => "embedded",
                    3 => "required",
                    5 => "incompatible",
                    _ => "optional",
                }
                .to_string(),
            })
            .collect(),
    }
}

/// Мод CurseForge как проект Modrinth.
pub fn to_project(m: &Value) -> Project {
    let loaders: BTreeSet<&str> =
        list(m, "latestFilesIndexes").iter().filter_map(|i| loader_by_type(u(i, "modLoader"))).collect();
    Project {
        id: project_id(u(m, "id")),
        slug: s(m, "slug").to_string(),
        title: s(m, "name").to_string(),
        description: s(m, "summary").to_string(),
        icon_url: m.get("logo").map(|l| s(l, "thumbnailUrl").to_string()).filter(|u| !u.is_empty()),
        categories: list(m, "categories").iter().map(|c| s(c, "name").to_string()).filter(|c| !c.is_empty()).collect(),
        loaders: loaders.into_iter().map(String::from).collect(),
        project_type: "mod".into(),
        updated: s(m, "dateModified").to_string(),
        page_url: page_url(m),
        ..Default::default()
    }
}

/// Раздел каталога → classId CurseForge.
pub fn class_id(project_type: &str) -> u64 {
    match project_type {
        "shader" => 6552,
        "resourcepack" => 12,
        "datapack" => 6945,
        "modpack" => CLASS_MODPACKS,
        _ => CLASS_MODS,
    }
}

/// Мод CurseForge как результат поиска Modrinth.
pub fn to_hit(m: &Value, project_type: &str) -> SearchHit {
    let categories: Vec<String> =
        list(m, "categories").iter().map(|c| s(c, "name").to_string()).filter(|c| !c.is_empty()).collect();
    let authors: Vec<&str> = list(m, "authors").iter().take(2).map(|a| s(a, "name")).collect();
    SearchHit {
        project_id: project_id(u(m, "id")),
        slug: s(m, "slug").to_string(),
        title: s(m, "name").to_string(),
        description: s(m, "summary").to_string(),
        author: authors.join(", "),
        icon_url: m.get("logo").map(|l| s(l, "thumbnailUrl").to_string()).filter(|u| !u.is_empty()),
        downloads: m.get("downloadCount").and_then(Value::as_f64).unwrap_or(0.0) as u64,
        follows: u(m, "thumbsUpCount"),
        date_modified: s(m, "dateModified").to_string(),
        display_categories: categories.clone(),
        categories,
        project_type: project_type.to_string(),
        page_url: page_url(m),
        ..Default::default()
    }
}

/// Сортировка каталога → sortField CurseForge (2 — популярность, 3 — обновление, 6 — загрузки, 11 — выход, 12 — оценка).
fn sort_field(index: &str) -> u64 {
    match index {
        "downloads" => 6,
        "updated" => 3,
        "newest" => 11,
        "follows" => 12,
        _ => 2,
    }
}

/// Описания и списки изменений CurseForge приходят в HTML — переводим в простой Markdown.
pub fn html_to_markdown(html: &str) -> String {
    use regex::Regex;
    let re = |p: &str| Regex::new(p).unwrap();
    let mut text = html.to_string();
    for tag in ["script", "style"] {
        text = re(&format!(r"(?is)<{tag}\b.*?</{tag}>")).replace_all(&text, "").into_owned();
    }
    text = re(r"(?i)<br\s*/?>").replace_all(&text, "\n").into_owned();
    text = re(r"(?i)<li[^>]*>").replace_all(&text, "\n- ").into_owned();
    text = re(r"(?i)<h([1-6])[^>]*>")
        .replace_all(&text, |c: &regex::Captures| {
            let level: usize = c[1].parse().unwrap_or(1);
            format!("\n\n{} ", "#".repeat((level + 2).min(6)))
        })
        .into_owned();
    text = re(r"(?i)</li>").replace_all(&text, "").into_owned();
    text = re(r"(?i)</(p|div|h[1-6]|ul|ol|tr)>").replace_all(&text, "\n").into_owned();
    for tag in ["strong", "b"] {
        text = re(&format!(r"(?is)<{tag}>(.*?)</{tag}>")).replace_all(&text, "**$1**").into_owned();
    }
    text = re(r#"(?is)<a\s[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
        .replace_all(&text, |c: &regex::Captures| format!("[{}]({})", &c[2], real_link(&c[1])))
        .into_owned();
    text = re(r"<[^>]+>").replace_all(&text, "").into_owned();
    text = re(r"\[\s*\]\([^)]*\)").replace_all(&text, "").into_owned(); // Ссылки-картинки
    text = unescape(&text);
    text = re(r"(?m)^#+\s*$").replace_all(&text, "").into_owned();
    let joined: Vec<&str> = text.trim().lines().map(str::trim_end).collect();
    re(r"\n{3,}").replace_all(&joined.join("\n"), "\n\n").into_owned()
}

fn unescape(text: &str) -> String {
    let re = regex::Regex::new(r"&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);").unwrap();
    re.replace_all(text, |c: &regex::Captures| {
        let name = &c[1];
        let code = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok()
        } else if let Some(dec) = name.strip_prefix('#') {
            dec.parse().ok()
        } else {
            match name {
                "amp" => Some(38),
                "lt" => Some(60),
                "gt" => Some(62),
                "quot" => Some(34),
                "apos" => Some(39),
                "nbsp" => Some(160),
                "mdash" => Some(0x2014),
                "ndash" => Some(0x2013),
                "hellip" => Some(0x2026),
                "laquo" => Some(0xAB),
                "raquo" => Some(0xBB),
                "copy" => Some(0xA9),
                _ => None,
            }
        };
        code.and_then(char::from_u32).map(String::from).unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// «/linkout?remoteUrl=…» (переходник CurseForge, адрес закодирован дважды) → настоящий адрес.
fn real_link(href: &str) -> String {
    if href.contains("linkout") {
        if let Some(remote) = href.split(['?', '&']).find_map(|p| p.strip_prefix("remoteUrl=")) {
            let once = percent_decode(remote);
            let twice = percent_decode(&once);
            if !twice.is_empty() {
                return twice;
            }
        }
    }
    if href.starts_with('/') {
        return format!("https://www.curseforge.com{href}");
    }
    href.to_string()
}

// --- Запросы ---

pub struct Client {
    agent: ureq::Agent,
    key: String,
    base: String,
}

impl Default for Client {
    fn default() -> Self {
        Self::new(API, &api_key())
    }
}

impl Client {
    pub fn new(base: &str, key: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .user_agent(&crate::modrinth::user_agent())
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build();
        Self { agent, key: key.to_string(), base: base.trim_end_matches('/').to_string() }
    }

    pub fn available(&self) -> bool {
        !self.key.is_empty()
    }

    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let mut request = self.agent.get(&format!("{}{}", self.base, path)).set("x-api-key", &self.key).set("Accept", "application/json");
        for (k, v) in query {
            request = request.query(k, v);
        }
        let response = request.call().with_context(|| tr!("CurseForge: запрос {0}", path))?;
        response.into_json().with_context(|| tr!("CurseForge: ответ {0}", path))
    }

    fn post(&self, path: &str, body: Value) -> Result<Value> {
        let response = self
            .agent
            .post(&format!("{}{}", self.base, path))
            .set("x-api-key", &self.key)
            .set("Accept", "application/json")
            .send_json(body)
            .with_context(|| tr!("CurseForge: запрос {0}", path))?;
        response.into_json().with_context(|| tr!("CurseForge: ответ {0}", path))
    }

    /// Отпечаток → (установленный файл, id мода). Только точные совпадения.
    pub fn match_fingerprints(&self, prints: &[u32]) -> Result<HashMap<u32, (Value, u64)>> {
        let mut prints = prints.to_vec();
        prints.sort_unstable();
        prints.dedup();
        let mut out = HashMap::new();
        if prints.is_empty() {
            return Ok(out);
        }
        let data = self.post(&format!("/fingerprints/{GAME_MINECRAFT}"), json!({"fingerprints": prints}))?;
        for m in data.get("data").map(|d| list(d, "exactMatches")).unwrap_or(&[]) {
            let file = m.get("file").cloned().unwrap_or(Value::Null);
            let Some(fp) = file.get("fileFingerprint").and_then(Value::as_u64) else { continue };
            let id = match u(m, "id") {
                0 => u(&file, "modId"),
                id => id,
            };
            out.insert(fp as u32, (file, id));
        }
        Ok(out)
    }

    /// Один файл мода (сведения CurseForge как есть).
    pub fn file(&self, mod_id: u64, file_id: u64) -> Result<Value> {
        Ok(self.get(&format!("/mods/{mod_id}/files/{file_id}"), &[])?.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Моды по номерам. Ключ — id мода.
    pub fn mods(&self, ids: &[u64]) -> Result<BTreeMap<u64, Value>> {
        let ids: BTreeSet<u64> = ids.iter().copied().filter(|&i| i != 0).collect();
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let data = self.post("/mods", json!({"modIds": ids, "filterPcOnly": true}))?;
        Ok(list(&data, "data").iter().map(|m| (u(m, "id"), m.clone())).collect())
    }

    pub fn get_mod(&self, id: u64) -> Result<Value> {
        Ok(self.get(&format!("/mods/{id}"), &[])?.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Файлы мода для версии игры и загрузчика, новые первыми. В сборке 26.4.1 — и файлы, отмеченные только 26.4.
    pub fn files(&self, id: u64, game_version: &str, loader: &str) -> Result<Vec<Value>> {
        let games = crate::compat::compatible_game_versions(game_version);
        let games: Vec<Option<&str>> = if games.is_empty() { vec![None] } else { games.iter().map(|g| Some(g.as_str())).collect() };
        let mut files: Vec<Value> = Vec::new();
        for game in games {
            let mut query = vec![("pageSize", "50".to_string())];
            if let Some(game) = game {
                query.push(("gameVersion", game.to_string()));
            }
            if let Some(code) = loader_type(loader) {
                query.push(("modLoaderType", code.to_string()));
            }
            for file in list(&self.get(&format!("/mods/{id}/files"), &query)?, "data") {
                if !files.iter().any(|f| f["id"] == file["id"]) {
                    files.push(file.clone());
                }
            }
        }
        files.sort_by(|a, b| s(b, "fileDate").cmp(s(a, "fileDate")));
        Ok(files)
    }

    /// Страница всех файлов проекта (выпуски сборки), как отдаёт CurseForge.
    pub fn files_page(&self, id: u64, index: u64, size: u64) -> Result<Vec<Value>> {
        let query = [("pageSize", size.to_string()), ("index", index.to_string())];
        Ok(list(&self.get(&format!("/mods/{id}/files"), &query)?, "data").to_vec())
    }

    /// Файлы мода для сборки. Quilt запускает и моды Fabric — спрашиваем оба загрузчика.
    pub fn files_for(&self, id: u64, game_version: &str, loader: &str) -> Result<Vec<Value>> {
        if loader == "quilt" {
            let mut merged: BTreeMap<u64, Value> = BTreeMap::new();
            for name in ["fabric", "quilt"] {
                for f in self.files(id, game_version, name)? {
                    merged.insert(u(&f, "id"), f);
                }
            }
            let mut files: Vec<Value> = merged.into_values().collect();
            files.sort_by(|a, b| s(b, "fileDate").cmp(s(a, "fileDate")));
            return Ok(files);
        }
        self.files(id, game_version, if loader_type(loader).is_some() { loader } else { "" })
    }

    /// Файлы по номерам (сборки CurseForge перечисляют моды как projectID + fileID).
    pub fn files_by_ids(&self, ids: &[u64]) -> Result<BTreeMap<u64, Value>> {
        let ids: Vec<u64> = ids.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
        let mut out = BTreeMap::new();
        for chunk in ids.chunks(FILES_CHUNK) {
            for file in list(&self.post("/mods/files", json!({"fileIds": chunk}))?, "data") {
                out.insert(u(file, "id"), file.clone());
            }
        }
        Ok(out)
    }

    /// Версии мода для игры и загрузчика в формате Modrinth (новые первыми).
    pub fn project_versions(&self, project: &str, game_version: &str, loader: &str) -> Result<Vec<Version>> {
        let id = mod_id(project).context(tr!("это не мод CurseForge"))?;
        let m = self.mods(&[id])?.remove(&id);
        let files = self.files_for(id, game_version, loader)?;
        Ok(files.iter().filter(|f| fits(f, game_version, loader)).map(|f| to_version(f, m.as_ref())).collect())
    }

    /// Полные сведения в формате, который понимает панель проекта каталога (как Modrinth GET /project).
    pub fn project(&self, project: &str) -> Result<Value> {
        let id = mod_id(project).context(tr!("это не мод CurseForge"))?;
        let m = self.get_mod(id)?;
        let body = self
            .get(&format!("/mods/{id}/description"), &[])
            .ok()
            .and_then(|d| d.get("data").and_then(Value::as_str).map(html_to_markdown))
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| s(&m, "summary").to_string());
        let p = to_project(&m);
        let links = m.get("links").cloned().unwrap_or(Value::Null);
        let gallery: Vec<Value> = list(&m, "screenshots")
            .iter()
            .filter(|x| !s(x, "url").is_empty())
            .map(|x| json!({"url": s(x, "url"), "raw_url": s(x, "url"), "title": s(x, "title"), "featured": false}))
            .collect();
        Ok(json!({
            "id": p.id, "slug": p.slug, "title": p.title, "description": p.description, "body": body,
            "icon_url": p.icon_url, "categories": p.categories, "loaders": p.loaders, "project_type": "mod",
            "updated": p.updated, "downloads": m.get("downloadCount").and_then(Value::as_f64).unwrap_or(0.0) as u64,
            "followers": u(&m, "thumbsUpCount"),
            "source_url": s(&links, "sourceUrl"), "issues_url": s(&links, "issuesUrl"), "wiki_url": s(&links, "wikiUrl"),
            "page_url": p.page_url, "gallery": gallery, "source": "curseforge",
            "allow_distribution": allows_distribution(&m),
        }))
    }

    /// Сведения о проектах. Ключ — «cf:id».
    pub fn projects(&self, ids: &[String]) -> Result<HashMap<String, Project>> {
        let nums: Vec<u64> = ids.iter().filter_map(|p| mod_id(p)).collect();
        Ok(self.mods(&nums)?.values().map(|m| (project_id(u(m, "id")), to_project(m))).collect())
    }

    pub fn file_changelog(&self, project: &str, file_id: u64) -> String {
        let Some(id) = mod_id(project) else { return String::new() };
        self.get(&format!("/mods/{id}/files/{file_id}/changelog"), &[])
            .ok()
            .and_then(|d| d.get("data").and_then(Value::as_str).map(html_to_markdown))
            .unwrap_or_default()
    }

    /// Поиск для каталога в формате Modrinth. Категория — номер категории CurseForge (первая из `categories`).
    pub fn search(&self, q: &SearchQuery) -> Result<SearchResult> {
        let mut params = vec![
            ("gameId", GAME_MINECRAFT.to_string()),
            ("classId", class_id(q.project_type).to_string()),
            ("searchFilter", q.query.to_string()),
            ("sortField", sort_field(q.index).to_string()),
            ("sortOrder", "desc".to_string()),
            ("index", q.offset.to_string()),
            ("pageSize", q.limit.clamp(1, 50).to_string()),
        ];
        if let Some(game) = q.game_version.filter(|g| !g.is_empty()) {
            params.push(("gameVersion", game.to_string()));
        }
        // Quilt-сборки берут и моды Fabric — фильтр по загрузчику для Quilt не ставим
        let loader = q.loaders.iter().copied().find(|l| loader_type(l).is_some());
        if let Some(code) = loader.filter(|l| *l != "quilt" && q.project_type == "mod").and_then(loader_type) {
            params.push(("modLoaderType", code.to_string()));
        }
        if let Some(c) = q.categories.iter().find_map(|c| c.parse::<u64>().ok()) {
            params.push(("categoryId", c.to_string()));
        }
        let data = self.get("/mods/search", &params)?;
        let total = data.get("pagination").map(|p| u(p, "totalCount")).unwrap_or(0);
        Ok(SearchResult {
            hits: list(&data, "data").iter().map(|m| to_hit(m, q.project_type)).collect(),
            total_hits: total.min(MAX_RESULTS),
            offset: q.offset,
        })
    }

    /// Категории раздела: (id, название) по алфавиту.
    pub fn categories(&self, project_type: &str) -> Result<Vec<(u64, String)>> {
        let data = self.get(
            "/categories",
            &[("gameId", GAME_MINECRAFT.to_string()), ("classId", class_id(project_type).to_string())],
        )?;
        let mut out: Vec<(u64, String)> = list(&data, "data")
            .iter()
            .filter(|c| c.get("isClass").and_then(Value::as_bool) != Some(true))
            .map(|c| (u(c, "id"), s(c, "name").to_string()))
            .collect();
        out.sort_by_key(|(_, name)| name.to_lowercase());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_python() {
        assert_eq!(fingerprint(b"hello world\n\tabc"), 844_733_774);
        assert_eq!(fingerprint(b""), 1_540_447_798);
        assert_eq!(fingerprint(b"abcdefg"), 184_182_053);
    }

    #[test]
    fn ids() {
        assert_eq!(project_id(238222), "cf:238222");
        assert_eq!(mod_id("cf:238222"), Some(238222));
        assert_eq!(mod_id("AANobbMI"), None);
        assert!(is_curseforge("cf:1") && !is_curseforge("P7dR8mSH"));
    }

    #[test]
    fn markdown_from_html() {
        let html = r#"<h2>Title</h2><p>Some <strong>bold</strong> &amp; <a href="/linkout?remoteUrl=https%253a%252f%252fexample.com">link</a></p><ul><li>one</li><li>two</li></ul>"#;
        assert_eq!(html_to_markdown(html), "#### Title\nSome **bold** & [link](https://example.com)\n\n- one\n- two");
    }

    #[test]
    fn version_from_file() {
        let file = json!({
            "id": 5, "modId": 7, "displayName": "Mod 1.2", "fileName": "mod-1.2.jar", "releaseType": 2,
            "fileDate": "2026-01-02T00:00:00Z", "gameVersions": ["1.21.1", "Fabric", "Client"],
            "downloadUrl": "https://edge/mod-1.2.jar", "fileLength": 10,
            "hashes": [{"algo": 2, "value": "md5"}, {"algo": 1, "value": "abc"}],
            "dependencies": [{"modId": 9, "relationType": 3}, {"modId": 0, "relationType": 3}],
        });
        let blocked = json!({"allowModDistribution": false, "links": {"websiteUrl": "https://cf/mod"}});
        let v = to_version(&file, None);
        assert_eq!((v.project_id.as_str(), v.version_type.as_str()), ("cf:7", "beta"));
        assert_eq!(v.game_versions, ["1.21.1"]);
        assert_eq!(v.loaders, ["fabric"]);
        assert_eq!(v.files[0].hashes["sha1"], "abc");
        assert_eq!(v.dependencies.len(), 1);
        let v = to_version(&file, Some(&blocked));
        assert!(v.files[0].url.is_empty());
        assert_eq!(v.files[0].manual_url, "https://cf/mod/files/5");
        assert!(fits(&file, "1.21.1", "quilt") && !fits(&file, "1.21.1", "forge") && fits(&file, "1.21.1", ""));
        assert_eq!(latest_file(std::slice::from_ref(&file), "1.21.1", "fabric", Channel::Release), None);
        assert!(latest_file(std::slice::from_ref(&file), "1.21.1", "fabric", Channel::Beta).is_some());
    }
}
