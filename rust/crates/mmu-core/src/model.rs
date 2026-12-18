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
            other => Err(tr!("неизвестный загрузчик: {0}", other)),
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
    pub fn key(self) -> &'static str {
        match self {
            Channel::Release => "release",
            Channel::Beta => "beta",
            Channel::Alpha => "alpha",
        }
    }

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
            other => Err(tr!("неизвестный канал: {0}", other)),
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
    /// Ни Modrinth, ни CurseForge, ни GitHub мод не знают
    #[default]
    NotFound,
    /// Обязательная зависимость, которой нет в папке (файла нет, есть что поставить)
    Required,
}

impl Status {
    pub fn title(self) -> &'static str {
        match self {
            Status::NotChecked => tr!("Не проверено"),
            Status::UpToDate => tr!("Актуально"),
            Status::UpdateAvailable => tr!("Есть обновление"),
            Status::WrongGame => tr!("Не для этой версии"),
            Status::Duplicate => tr!("Дубликат"),
            Status::NotFound => tr!("Не найден"),
            Status::Required => tr!("Не установлен"),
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
    /// Тот же мод стоит из другого каталога («Modrinth»): `duplicate_of` — его файл
    pub duplicate_source: Option<String>,
    /// Лишние копии этого мода (имена файлов)
    pub duplicates: Vec<String>,
    /// Проблемы: «нужен X», «несовместим с Y», «конфликт версий Z»
    pub issues: Vec<String>,
    /// Каким модам нужен (названия)
    pub required_by: Vec<String>,
    /// Зависимости последней (или установленной) версии: (id проекта, тип) — для дерева
    pub deps: Vec<(String, String)>,
    /// id модов из метаданных jar
    pub mod_ids: Vec<String>,
    /// Ссылки из метаданных jar (исходники, сайт) — для связи с GitHub
    #[serde(skip)]
    pub jar_urls: Vec<String>,
    /// Страница проекта не на Modrinth (CurseForge, GitHub)
    pub web_url: Option<String>,
    /// Похоже, лишняя библиотека: пояснение (см. [`crate::unused`])
    pub unused: Option<String>,
    /// Обновление появилось после прошлого запуска программы (`is:new`)
    #[serde(skip)]
    pub is_new: bool,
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

    /// Можно ли обновить автоматически: есть новая версия, которую разрешено скачивать, а мод не выключен.
    pub fn can_update(&self) -> bool {
        self.status == Status::UpdateAvailable && !self.disabled && self.download_url().is_some()
    }

    /// Недостающую зависимость можно поставить сразу.
    pub fn can_install(&self) -> bool {
        self.status == Status::Required && self.download_url().is_some()
    }

    /// Адрес новой версии (нет — автор CurseForge запретил скачивание программами или версии нет).
    pub fn download_url(&self) -> Option<&str> {
        self.latest.as_ref()?.primary_file().map(|f| f.url.as_str()).filter(|u| !u.is_empty())
    }

    /// Новая версия есть, но скачать её можно только вручную со страницы: адрес страницы.
    pub fn manual_url(&self) -> Option<&str> {
        let file = self.latest.as_ref()?.primary_file()?;
        (file.url.is_empty() && !file.manual_url.is_empty()).then_some(file.manual_url.as_str())
    }

    /// Ключ строки списка: имя файла, а у недостающей зависимости — «dep:» и id проекта.
    pub fn row_key(&self) -> String {
        if self.has_file() {
            self.file_name.clone()
        } else {
            format!("dep:{}", self.project_id.as_deref().unwrap_or(&self.name))
        }
    }

    /// Файл есть в папке (у недостающей зависимости его нет).
    pub fn has_file(&self) -> bool {
        !self.path.as_os_str().is_empty()
    }

    /// Откуда мод: Modrinth, CurseForge или GitHub.
    pub fn source(&self) -> &'static str {
        match self.project_id.as_deref() {
            Some(p) if p.starts_with("cf:") => "CurseForge",
            Some(p) if p.starts_with("gh:") => "GitHub",
            _ => "Modrinth",
        }
    }

    /// Ключ для закрепления, заметок и избранного: проект Modrinth или имя файла (как `view_model.pin_key`).
    pub fn key(&self) -> String {
        self.project_id.clone().unwrap_or_else(|| crate::jar::enabled_name(&self.file_name).to_string())
    }

    /// Страница мода: на Modrinth, иначе на CurseForge или GitHub.
    pub fn page_url(&self, project_type: &str) -> Option<String> {
        if let Some(url) = self.web_url.as_ref().filter(|u| !u.is_empty()) {
            return Some(url.clone());
        }
        if self.source() != "Modrinth" {
            return None;
        }
        let id = self.slug.as_ref().or(self.project_id.as_ref())?;
        Some(format!("https://modrinth.com/{project_type}/{id}"))
    }

    /// Только для клиента / только для сервера / для обоих (по сведениям Modrinth).
    pub fn side(&self) -> Option<&'static str> {
        match (self.client_side.as_str(), self.server_side.as_str()) {
            ("required" | "optional", "unsupported") => Some(tr!("только клиент")),
            ("unsupported", "required" | "optional") => Some(tr!("только сервер")),
            ("", _) | (_, "") => None,
            _ => Some(tr!("клиент и сервер")),
        }
    }
}
