//! Запросы к Modrinth API v2.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const API_BASE: &str = "https://api.modrinth.com/v2";
const HASH_CHUNK: usize = 500;
const IDS_CHUNK: usize = 100;

/// Modrinth просит указывать в User-Agent, кто делает запросы.
pub fn user_agent() -> String {
    format!("TheMrEvgen/MinecraftModUpdater/{} (https://github.com/TheMrEvgen/MinecraftModUpdater)", crate::VERSION)
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct VersionFile {
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub hashes: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Dependency {
    pub project_id: Option<String>,
    pub version_id: Option<String>,
    #[serde(default)]
    pub dependency_type: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Version {
    pub id: String,
    pub project_id: String,
    #[serde(default)]
    pub version_number: String,
    #[serde(default)]
    pub version_type: String,
    #[serde(default)]
    pub date_published: String,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub loaders: Vec<String>,
    #[serde(default)]
    pub files: Vec<VersionFile>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
}

impl Version {
    /// Основной файл версии; если флаг primary нигде не стоит — первый.
    pub fn primary_file(&self) -> Option<&VersionFile> {
        self.files.iter().find(|f| f.primary).or_else(|| self.files.first())
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Project {
    pub id: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub icon_url: Option<String>,
    #[serde(default)]
    pub client_side: String,
    #[serde(default)]
    pub server_side: String,
    #[serde(default)]
    pub categories: Vec<String>,
}

/// Действительно ли `candidate` новее `current`. Сравнение по id и дате публикации: простое «номера разные»
/// предлагало «обновиться» на старый релиз, если стояла свежая бета.
pub fn is_newer(candidate: Option<&Version>, current: Option<&Version>) -> bool {
    let Some(candidate) = candidate else { return false };
    let Some(current) = current else { return true };
    if !candidate.id.is_empty() && candidate.id == current.id {
        return false;
    }
    if candidate.version_number == current.version_number {
        return false;
    }
    match (
        DateTime::parse_from_rfc3339(&candidate.date_published),
        DateTime::parse_from_rfc3339(&current.date_published),
    ) {
        (Ok(a), Ok(b)) => a > b,
        _ => true,
    }
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
}

impl Default for Client {
    fn default() -> Self {
        Self::new(API_BASE)
    }
}

impl Client {
    pub fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .user_agent(&user_agent())
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build();
        Self { agent, base: base.trim_end_matches('/').to_string() }
    }

    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    fn post<T: for<'de> Deserialize<'de>>(&self, path: &str, body: serde_json::Value) -> Result<T> {
        let url = format!("{}{}", self.base, path);
        let response = self.agent.post(&url).send_json(body).with_context(|| format!("запрос {path}"))?;
        response.into_json().with_context(|| format!("ответ {path}"))
    }

    fn get<T: for<'de> Deserialize<'de>>(&self, path: &str, query: &[(&str, &str)]) -> Result<T> {
        let url = format!("{}{}", self.base, path);
        let mut request = self.agent.get(&url);
        for (k, v) in query {
            request = request.query(k, v);
        }
        let response = request.call().with_context(|| format!("запрос {path}"))?;
        response.into_json().with_context(|| format!("ответ {path}"))
    }

    /// Установленные версии по SHA-1 (POST /version_files). Ключ — хеш.
    pub fn versions_by_hashes(&self, sha1s: &[String]) -> Result<HashMap<String, Version>> {
        let mut out = HashMap::new();
        for chunk in sha1s.chunks(HASH_CHUNK) {
            let part: HashMap<String, Version> =
                self.post("/version_files", json!({"hashes": chunk, "algorithm": "sha1"}))?;
            out.extend(part);
        }
        Ok(out)
    }

    /// Последние подходящие версии сразу для всех файлов (POST /version_files/update). Ключ — хеш.
    pub fn latest_by_hashes(
        &self,
        sha1s: &[String],
        game_version: &str,
        loaders: &[&str],
        version_types: &[&str],
    ) -> Result<HashMap<String, Version>> {
        let mut out = HashMap::new();
        for chunk in sha1s.chunks(HASH_CHUNK) {
            let part: HashMap<String, Version> = self.post(
                "/version_files/update",
                json!({
                    "hashes": chunk, "algorithm": "sha1", "loaders": loaders,
                    "game_versions": [game_version], "version_types": version_types,
                }),
            )?;
            out.extend(part);
        }
        Ok(out)
    }

    /// Сведения о проектах (GET /projects?ids=[...]). Ключ — id проекта.
    pub fn projects(&self, ids: &[String]) -> Result<HashMap<String, Project>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(IDS_CHUNK) {
            let ids_json = serde_json::to_string(chunk)?;
            let list: Vec<Project> = self.get("/projects", &[("ids", &ids_json)])?;
            out.extend(list.into_iter().map(|p| (p.id.clone(), p)));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(id: &str, number: &str, date: &str) -> Version {
        Version { id: id.into(), version_number: number.into(), date_published: date.into(), ..Default::default() }
    }

    #[test]
    fn newer_by_date_not_by_number() {
        let beta = version("b", "2.0-beta", "2026-05-02T00:00:00Z");
        let release = version("r", "1.9", "2026-04-01T00:00:00.123Z");
        assert!(!is_newer(Some(&release), Some(&beta)), "старый релиз не новее свежей беты");
        assert!(is_newer(Some(&beta), Some(&release)));
        assert!(!is_newer(Some(&beta), Some(&beta)));
        assert!(!is_newer(None, Some(&beta)));
        assert!(is_newer(Some(&beta), None));
    }

    #[test]
    fn parses_modrinth_version_json() {
        let raw = r#"{"id":"v1","project_id":"p1","version_number":"1.0","date_published":"2026-01-01T00:00:00Z",
            "game_versions":["1.21.1"],"loaders":["fabric"],"version_type":"release",
            "files":[{"url":"https://x/a.jar","filename":"a.jar","primary":false,"size":3,"hashes":{"sha1":"aa"}},
                     {"url":"https://x/b.jar","filename":"b.jar","primary":true,"size":4,"hashes":{}}],
            "dependencies":[{"project_id":"p2","version_id":null,"file_name":null,"dependency_type":"required"}],
            "extra_field":"ignored"}"#;
        let v: Version = serde_json::from_str(raw).unwrap();
        assert_eq!(v.primary_file().unwrap().filename, "b.jar");
        assert_eq!(v.dependencies[0].project_id.as_deref(), Some("p2"));
    }
}
