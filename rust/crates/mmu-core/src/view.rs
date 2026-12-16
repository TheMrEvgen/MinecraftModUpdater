//! Подготовка списка модов для показа, без интерфейса (перенос `view_model.py`):
//! подписи и цвета статусов, группы, фильтры-карточки, метки, поиск, сортировка, размеры.

use std::collections::{HashMap, HashSet};

use crate::model::{ModEntry, Status};

/// Цветовая роль подписи (токен темы).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Accent,
    Warning,
    Danger,
    Faint,
    Info,
    Success,
}

impl Tone {
    pub fn index(self) -> i32 {
        self as i32
    }
}

/// Личные отметки пользователя: закрепления, избранное, заметки, метки.
#[derive(Debug, Default, Clone)]
pub struct Personal {
    pub pinned: HashSet<String>,
    pub favorites: HashSet<String>,
    pub notes: HashMap<String, String>,
    pub tags: HashMap<String, Vec<String>>,
}

impl Personal {
    pub fn is_pinned(&self, e: &ModEntry) -> bool {
        self.pinned.contains(&e.key())
    }
    pub fn is_favorite(&self, e: &ModEntry) -> bool {
        self.favorites.contains(&e.key())
    }
    pub fn note<'a>(&'a self, e: &ModEntry) -> &'a str {
        self.notes.get(&e.key()).map(String::as_str).unwrap_or("")
    }
}

pub fn status_label(e: &ModEntry, p: &Personal) -> (&'static str, Tone) {
    if e.disabled {
        return ("Выключен", Tone::Faint);
    }
    if e.status == Status::UpdateAvailable && p.is_pinned(e) {
        return ("Закреплён", Tone::Muted);
    }
    match e.status {
        Status::NotChecked => ("Не проверено", Tone::Faint),
        Status::UpToDate => ("Актуально", Tone::Muted),
        Status::UpdateAvailable => ("Обновление", Tone::Accent),
        Status::WrongGame => ("Не для этой версии", Tone::Warning),
        Status::Duplicate => ("Дубликат", Tone::Danger),
        Status::NotFound => ("Нет в каталогах", Tone::Faint),
        Status::Required => ("Не установлен", Tone::Warning),
    }
}

pub fn is_problem(e: &ModEntry) -> bool {
    matches!(e.status, Status::WrongGame | Status::Duplicate | Status::Required) || (!e.disabled && !e.issues.is_empty())
        || e.duplicate_source.is_some()
}

/// Попадает в «Обновить всё»: есть что скачать, не закреплён и не выключен.
pub fn is_updatable(e: &ModEntry, p: &Personal) -> bool {
    e.can_update() && !p.is_pinned(e)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Problems,
    Updates,
    Install,
    Ok,
    NotFound,
    Disabled,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Problems => "Проблемы",
            Group::Updates => "Обновления",
            Group::Install => "К установке",
            Group::Ok => "Актуальные",
            Group::NotFound => "Нет в каталогах",
            Group::Disabled => "Выключенные",
        }
    }
}

pub fn group_of(e: &ModEntry, p: &Personal) -> Group {
    if e.disabled {
        Group::Disabled
    } else if e.status == Status::Required {
        Group::Install
    } else if is_problem(e) {
        Group::Problems
    } else if e.status == Status::UpdateAvailable && !p.is_pinned(e) {
        Group::Updates
    } else if e.status == Status::NotFound {
        Group::NotFound
    } else {
        Group::Ok
    }
}

/// Фильтр-карточка над списком.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Category {
    #[default]
    All,
    Updates,
    Problems,
    NotFound,
    Disabled,
    Install,
}

impl Category {
    pub const ALL: [Category; 6] =
        [Category::All, Category::Updates, Category::Problems, Category::NotFound, Category::Disabled, Category::Install];

    pub fn title(self) -> &'static str {
        match self {
            Category::All => "Все",
            Category::Updates => "Обновления",
            Category::Problems => "Проблемы",
            Category::NotFound => "Нет в каталогах",
            Category::Disabled => "Выключенные",
            Category::Install => "К установке",
        }
    }

    pub fn matches(self, e: &ModEntry, p: &Personal) -> bool {
        match self {
            Category::All => true,
            Category::Updates => is_updatable(e, p),
            Category::Problems => is_problem(e),
            Category::NotFound => e.status == Status::NotFound,
            Category::Disabled => e.disabled,
            Category::Install => e.status == Status::Required,
        }
    }
}

pub fn category_counts(entries: &[ModEntry], p: &Personal) -> [usize; 6] {
    Category::ALL.map(|c| entries.iter().filter(|e| c.matches(e, p)).count())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// Сначала важное (с заголовками групп)
    #[default]
    Status,
    Name,
    Updated,
    Size,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Status, Sort::Name, Sort::Updated, Sort::Size];
    pub fn title(self) -> &'static str {
        match self {
            Sort::Status => "Сначала важное",
            Sort::Name => "По имени",
            Sort::Updated => "Недавно обновлённые",
            Sort::Size => "По размеру",
        }
    }
}

const LOADER_CATEGORIES: &[&str] = &[
    "fabric", "forge", "neoforge", "quilt", "liteloader", "modloader", "rift", "iris", "optifine", "babric",
    "bta-babric", "legacy-fabric", "ornithe", "nilloader", "java-agent", "geyser", "canvas", "vanilla", "minecraft",
    "datapack", "bukkit", "paper", "spigot", "folia", "sponge", "velocity", "waterfall", "bungeecord", "purpur",
];

/// Категория-загрузчик (fabric, paper…) — в метках не показывается.
pub fn is_loader_category(c: &str) -> bool {
    LOADER_CATEGORIES.contains(&c)
}

pub fn category_label(c: &str) -> &str {
    match c {
        "adventure" => "приключения",
        "cursed" => "необычное",
        "decoration" => "декор",
        "economy" => "экономика",
        "equipment" => "снаряжение",
        "food" => "еда",
        "game-mechanics" => "механики",
        "library" => "библиотека",
        "magic" => "магия",
        "management" => "управление",
        "minigame" => "мини-игры",
        "mobs" => "мобы",
        "optimization" => "оптимизация",
        "social" => "общение",
        "storage" => "хранение",
        "technology" => "технологии",
        "transportation" => "транспорт",
        "utility" => "утилиты",
        "worldgen" => "генерация мира",
        "atmosphere" => "атмосфера",
        "bloom" => "свечение",
        "cartoon" => "мультяшные",
        "colored-lighting" => "цветной свет",
        "fantasy" => "фэнтези",
        "foliage" => "растительность",
        "high" => "мощные ПК",
        "low" => "слабые ПК",
        "medium" => "средние ПК",
        "path-tracing" => "трассировка пути",
        "pbr" => "PBR",
        "potato" => "очень слабые ПК",
        "realistic" => "реализм",
        "reflections" => "отражения",
        "screenshot" => "для скриншотов",
        "semi-realistic" => "полуреализм",
        "shadows" => "тени",
        "vanilla-like" => "как в ванилле",
        "combat" => "бой",
        "core-shaders" => "core-шейдеры",
        "gui" => "интерфейс",
        "audio" => "звуки",
        "blocks" => "блоки",
        "entities" => "существа",
        "environment" => "окружение",
        "fonts" => "шрифты",
        "items" => "предметы",
        "locale" => "перевод",
        "models" => "модели",
        "simplistic" => "минимализм",
        "themed" => "тематические",
        "tweaks" => "твики",
        "utility-pack" => "полезное",
        other => other,
    }
}

/// Метки мода: (ключ, подпись) — категории Modrinth, сторона и метки пользователя.
pub fn entry_tags(e: &ModEntry, p: &Personal) -> Vec<(String, String)> {
    let mut tags: Vec<(String, String)> = e
        .categories
        .iter()
        .filter(|c| !LOADER_CATEGORIES.contains(&c.as_str()))
        .map(|c| (format!("cat:{c}"), category_label(c).to_string()))
        .collect();
    if !e.client_side.is_empty() && !e.server_side.is_empty() {
        let side = if e.server_side == "unsupported" {
            ("side:client", "только клиент")
        } else if e.client_side == "unsupported" {
            ("side:server", "только сервер")
        } else if e.client_side == "required" && e.server_side == "required" {
            ("side:both", "клиент и сервер")
        } else {
            ("side:any", "клиент или сервер")
        };
        tags.push((side.0.to_string(), side.1.to_string()));
    }
    for tag in p.tags.get(&e.key()).into_iter().flatten() {
        tags.push((format!("user:{tag}"), tag.clone()));
    }
    tags
}

/// Все метки списка: (ключ, подпись, число модов), по убыванию числа.
pub fn collect_tags(entries: &[ModEntry], p: &Personal) -> Vec<(String, String, usize)> {
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();
    for e in entries {
        for (key, title) in entry_tags(e, p) {
            counts.entry(key).or_insert((title, 0)).1 += 1;
        }
    }
    let mut out: Vec<_> = counts.into_iter().map(|(k, (t, n))| (k, t, n)).collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
    out
}

/// Вторая строка под названием и её цвет.
pub fn subtitle(e: &ModEntry) -> (String, Option<Tone>) {
    let issues = entry_issues(e);
    if !issues.is_empty() {
        let tone = if e.duplicate_of.is_some() { Tone::Danger } else { Tone::Warning };
        return (format!("⚠ {}", capitalize(&issues.join(", "))), Some(tone));
    }
    if let (Some(version), Some(_)) = (e.new_version(), e.manual_url()) {
        return (format!("Новая версия {version} — автор разрешает скачивать её только с сайта CurseForge"), Some(Tone::Info));
    }
    if e.status == Status::Required && !e.required_by.is_empty() {
        return (format!("Нужен для: {}", e.required_by.join(", ")), Some(Tone::Warning));
    }
    if !e.description.is_empty() {
        return (e.description.split_whitespace().collect::<Vec<_>>().join(" "), None);
    }
    if !e.required_by.is_empty() {
        return (format!("Зависимость для: {}", e.required_by.join(", ")), None);
    }
    (e.file_name.clone(), None)
}

/// Проблемы мода одной строкой: дубликаты, другая версия игры, недостающие и несовместимые зависимости.
pub fn entry_issues(e: &ModEntry) -> Vec<String> {
    let mut issues = Vec::new();
    match (&e.duplicate_of, &e.duplicate_source) {
        (Some(file), Some(source)) => {
            issues.push(format!("этот мод уже стоит с {source} ({file}) — оставьте одну копию, иначе игра упадёт"))
        }
        (Some(file), None) => issues.push(format!("лишняя копия — основной файл {file}")),
        _ if !e.duplicates.is_empty() => issues.push(format!("дубликат: {}", e.duplicates.join(", "))),
        _ => {}
    }
    if e.disabled {
        return issues; // Выключенный мод не загружается — его зависимости не важны
    }
    issues.extend(e.reason.iter().cloned());
    issues.extend(e.issues.iter().cloned());
    issues
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn search_text(e: &ModEntry, p: &Personal) -> String {
    let tags: Vec<String> = entry_tags(e, p).into_iter().map(|(_, t)| t).collect();
    [
        e.name.as_str(),
        e.description.as_str(),
        e.file_name.as_str(),
        p.note(e),
        e.project_id.as_deref().unwrap_or(""),
        e.slug.as_deref().unwrap_or(""),
        &tags.join(" "),
    ]
    .join(" ")
    .to_lowercase()
}

/// Слова запроса; кавычки объединяют слова: `tag:"без категории"` — одно слово `tag:без категории`.
pub fn query_words(query: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in query.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Поиск: все слова запроса есть в тексте мода; `tag:` — по меткам, `is:` — по состоянию.
pub fn matches_query(e: &ModEntry, p: &Personal, query: &str) -> bool {
    let text = search_text(e, p);
    query_words(query).into_iter().all(|word| {
        let word = word.to_lowercase();
        if let Some(tag) = word.strip_prefix("tag:") {
            return entry_tags(e, p).iter().any(|(k, t)| t.to_lowercase().contains(tag) || k.ends_with(tag))
                || (tag == "без категории" && !entry_tags(e, p).iter().any(|(k, _)| k.starts_with("cat:")));
        }
        match word.as_str() {
            "is:fav" | "is:favorite" => p.is_favorite(e),
            "is:pinned" => p.is_pinned(e),
            "is:disabled" => e.disabled,
            "is:update" => is_updatable(e, p),
            "is:problem" => is_problem(e),
            "side:client" => e.server_side == "unsupported",
            "side:server" => e.client_side == "unsupported",
            "side:both" => e.client_side == "required" && e.server_side == "required",
            "side:any" => {
                !e.client_side.is_empty()
                    && !e.server_side.is_empty()
                    && e.client_side != "unsupported"
                    && e.server_side != "unsupported"
                    && !(e.client_side == "required" && e.server_side == "required")
            }
            _ => text.contains(&word),
        }
    })
}

/// Строка списка: заголовок группы или мод (индекс в исходном списке).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Header { title: &'static str, count: usize },
    Mod(usize),
}

/// Отфильтрованный и отсортированный список. При «Сначала важное» — с заголовками групп.
pub fn build_rows(
    entries: &[ModEntry],
    p: &Personal,
    category: Category,
    query: &str,
    tag: Option<&str>,
    sort: Sort,
    group_headers: bool,
) -> Vec<Row> {
    let mut picked: Vec<usize> = (0..entries.len())
        .filter(|&i| {
            let e = &entries[i];
            category.matches(e, p)
                && (query.trim().is_empty() || matches_query(e, p, query))
                && tag.map(|t| entry_tags(e, p).iter().any(|(k, _)| k == t)).unwrap_or(true)
        })
        .collect();
    let name = |i: &usize| entries[*i].name.to_lowercase();
    let fav = |i: &usize| !p.is_favorite(&entries[*i]);
    match sort {
        Sort::Status => picked.sort_by_key(|i| (group_of(&entries[*i], p), fav(i), name(i))),
        Sort::Name => picked.sort_by_key(|i| (fav(i), name(i))),
        Sort::Updated => picked.sort_by_key(|i| {
            let e = &entries[*i];
            let date = e.latest.as_ref().map(|v| v.date_published.clone()).unwrap_or_else(|| e.date.clone());
            (fav(i), std::cmp::Reverse(date), name(i))
        }),
        Sort::Size => picked.sort_by_key(|i| (std::cmp::Reverse(entries[*i].size), name(i))),
    }
    if sort != Sort::Status || !group_headers {
        return picked.into_iter().map(Row::Mod).collect();
    }
    let mut rows = Vec::with_capacity(picked.len() + 5);
    let mut current: Option<Group> = None;
    for (n, &i) in picked.iter().enumerate() {
        let group = group_of(&entries[i], p);
        if current != Some(group) {
            current = Some(group);
            let count = picked[n..].iter().take_while(|&&j| group_of(&entries[j], p) == group).count();
            rows.push(Row::Header { title: group.title(), count });
        }
        rows.push(Row::Mod(i));
    }
    rows
}

pub fn format_size(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["Б", "КБ", "МБ", "ГБ"] {
        if value < 1024.0 || unit == "ГБ" {
            return if unit == "Б" || unit == "КБ" {
                format!("{value:.0} {unit}")
            } else {
                format!("{value:.1} {unit}").replace('.', ",")
            };
        }
        value /= 1024.0;
    }
    String::new()
}

/// ГГГГ-ММ-ДД → ДД.ММ.ГГГГ.
pub fn format_date(date: &str) -> String {
    let parts: Vec<&str> = date.get(..10).unwrap_or(date).split('-').collect();
    match parts.as_slice() {
        [y, m, d] => format!("{d}.{m}.{y}"),
        _ => date.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, status: Status) -> ModEntry {
        ModEntry {
            name: name.into(),
            file_name: format!("{name}.jar"),
            status,
            project_id: Some(name.to_lowercase()),
            latest: (status == Status::UpdateAvailable).then(|| crate::modrinth::Version {
                files: vec![crate::modrinth::VersionFile { url: "https://x/y.jar".into(), ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn groups_and_headers() {
        let mut off = entry("Off", Status::UpToDate);
        off.disabled = true;
        let mut entries = vec![
            entry("Zeta", Status::UpToDate),
            entry("Alpha", Status::UpdateAvailable),
            entry("Wrong", Status::WrongGame),
            off,
            entry("Lost", Status::NotFound),
        ];
        let p = Personal::default();
        let mut missing = entry("Lib", Status::Required);
        missing.required_by = vec!["Zeta".into()];
        entries.push(missing);
        let rows = build_rows(&entries, &p, Category::All, "", None, Sort::Status, true);
        let titles: Vec<String> = rows.iter().map(|r| match r {
            Row::Header { title, count } => format!("# {title} {count}"),
            Row::Mod(i) => entries[*i].name.clone(),
        }).collect();
        assert_eq!(titles, ["# Проблемы 1", "Wrong", "# Обновления 1", "Alpha", "# К установке 1", "Lib",
                            "# Актуальные 1", "Zeta", "# Нет в каталогах 1", "Lost", "# Выключенные 1", "Off"]);
        assert_eq!(category_counts(&entries, &p), [6, 1, 2, 1, 1, 1]);
        assert_eq!(subtitle(&entries[5]).0, "Нужен для: Zeta");
    }

    #[test]
    fn pinned_update_is_not_an_update() {
        let entries = [entry("Sodium", Status::UpdateAvailable)];
        let mut p = Personal::default();
        p.pinned.insert("sodium".into());
        assert_eq!(status_label(&entries[0], &p).0, "Закреплён");
        assert!(!is_updatable(&entries[0], &p));
        assert_eq!(group_of(&entries[0], &p), Group::Ok);
    }

    #[test]
    fn search_and_tags() {
        let mut e = entry("Sodium", Status::UpToDate);
        e.description = "Rendering engine".into();
        e.categories = vec!["optimization".into(), "fabric".into()];
        e.client_side = "required".into();
        e.server_side = "unsupported".into();
        let mut p = Personal::default();
        p.notes.insert("sodium".into(), "не обновлять".into());
        assert!(matches_query(&e, &p, "render"));
        assert!(matches_query(&e, &p, "обновлять"));
        assert!(matches_query(&e, &p, "tag:оптимизация side:client"));
        assert!(!matches_query(&e, &p, "is:fav"));
        let tags: Vec<String> = entry_tags(&e, &p).into_iter().map(|(_, t)| t).collect();
        assert_eq!(tags, ["оптимизация", "только клиент"]);
    }

    #[test]
    fn sizes_and_dates() {
        assert_eq!(format_size(500), "500 Б");
        assert_eq!(format_size(176 * 1024), "176 КБ");
        assert_eq!(format_size(3_460_000), "3,3 МБ");
        assert_eq!(format_date("2026-09-06T10:00:00Z"), "06.09.2026");
    }

    #[test]
    fn quoted_query() {
        assert_eq!(query_words(r#"tag:"без категории"  sodium"#), ["tag:без категории", "sodium"]);
        let p = Personal::default();
        let plain = ModEntry { name: "Plain".into(), file_name: "plain.jar".into(), ..Default::default() };
        assert!(matches_query(&plain, &p, r#"tag:"без категории""#));
        let both = ModEntry { client_side: "required".into(), server_side: "required".into(), ..plain.clone() };
        assert!(matches_query(&both, &p, "side:both"));
        assert!(!matches_query(&both, &p, "side:any"));
    }
}
