//! Общие типы: загрузчик, канал обновлений, мод и его состояние.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::Serialize;

use crate::modrinth::Version;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl Loader {
    pub const ALL: [Loader; 4] = [Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge];

    pub fn as_str(self) -> &'static str {
        match self {
            Loader::Fabric => "fabric",
            Loader::Quilt => "quilt",
            Loader::Forge => "forge",
            Loader::NeoForge => "neoforge",
        }
    }
}

impl fmt::Display for Loader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Loader {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fabric" => Ok(Loader::Fabric),
            "quilt" => Ok(Loader::Quilt),
            "forge" => Ok(Loader::Forge),
            "neoforge" => Ok(Loader::NeoForge),
            other => Err(format!("неизвестный загрузчик: {other}")),
        }
    }
}

/// Какие типы версий Modrinth считаются допустимыми.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Channel {
    #[default]
    Release,
    Beta,
    Alpha,
}

impl Channel {
    pub fn version_types(self) -> &'static [&'static str] {
        match self {
            Channel::Release => &["release"],
            Channel::Beta => &["release", "beta"],
            Channel::Alpha => &["release", "beta", "alpha"],
        }
    }
}

impl FromStr for Channel {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "release" => Ok(Channel::Release),
            "beta" => Ok(Channel::Beta),
            "alpha" => Ok(Channel::Alpha),
            other => Err(format!("неизвестный канал: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Файл прочитан, но ещё не проверен по каталогам
    NotChecked,
    UpToDate,
    UpdateAvailable,
    /// Стоит версия для другой игры или загрузчика, подходящей ещё нет
    WrongGame,
    /// Лишняя копия мода, который уже есть в папке
    Duplicate,
    /// Ни Modrinth, ни (пока) другие источники мод не знают
    #[default]
    NotFound,
}

impl Status {
    pub fn title(self) -> &'static str {
        match self {
            Status::NotChecked => "Не проверено",
            Status::UpToDate => "Актуально",
            Status::UpdateAvailable => "Есть обновление",
            Status::WrongGame => "Не для этой версии",
            Status::Duplicate => "Дубликат",
            Status::NotFound => "Не найден",
        }
    }
}

/// Один файл из папки mods и всё, что о нём известно.
#[derive(Debug, Clone, Serialize, Default)]
pub struct ModEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub name: String,
    pub local_version: String,
    pub disabled: bool,
    pub sha1: String,
    /// Размер файла, байт
    pub size: u64,
    /// Дата: выхода установленной версии (с Modrinth), иначе изменения файла — ГГГГ-ММ-ДД
    pub date: String,
    pub project_id: Option<String>,
    pub slug: Option<String>,
    pub description: String,
    pub icon_url: Option<String>,
    /// Стороны с Modrinth: required / optional / unsupported
    pub client_side: String,
    pub server_side: String,
    pub categories: Vec<String>,
    /// Последнее обновление проекта на Modrinth (ISO 8601) — по нему видны заброшенные моды
    pub project_updated: String,
    #[serde(skip)]
    pub installed: Option<Version>,
    #[serde(skip)]
    pub latest: Option<Version>,
    pub status: Status,
    /// Пояснение к [`Status::WrongGame`]
    pub reason: Option<String>,
    /// Для [`Status::Duplicate`]: имя основного файла
    pub duplicate_of: Option<String>,
}

impl ModEntry {
    /// Версия, которую показываем: номер с Modrinth, иначе из самого файла.
    pub fn current_version(&self) -> &str {
        self.installed.as_ref().map(|v| v.version_number.as_str()).unwrap_or(&self.local_version)
    }

    pub fn new_version(&self) -> Option<&str> {
        (self.status == Status::UpdateAvailable)
            .then(|| self.latest.as_ref().map(|v| v.version_number.as_str()))
            .flatten()
    }

    /// Можно ли обновить автоматически: есть новая версия, а мод не выключен (как в Python-версии).
    pub fn can_update(&self) -> bool {
        self.status == Status::UpdateAvailable && !self.disabled && self.latest.is_some()
    }

    /// Ключ для закрепления, заметок и избранного: проект Modrinth или имя файла (как `view_model.pin_key`).
    pub fn key(&self) -> String {
        self.project_id.clone().unwrap_or_else(|| crate::jar::enabled_name(&self.file_name).to_string())
    }

    /// Страница мода на Modrinth.
    pub fn page_url(&self, project_type: &str) -> Option<String> {
        let id = self.slug.as_ref().or(self.project_id.as_ref())?;
        Some(format!("https://modrinth.com/{project_type}/{id}"))
    }

    /// Только для клиента / только для сервера / для обоих (по сведениям Modrinth).
    pub fn side(&self) -> Option<&'static str> {
        match (self.client_side.as_str(), self.server_side.as_str()) {
            ("required" | "optional", "unsupported") => Some("только клиент"),
            ("unsupported", "required" | "optional") => Some("только сервер"),
            ("", _) | (_, "") => None,
            _ => Some("клиент и сервер"),
        }
    }
}
