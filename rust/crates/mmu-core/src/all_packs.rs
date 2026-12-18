//! Все сборки сразу: поиск мода по всем сборкам и место на диске (перенос `all_packs.py`).
//!
//! Одинаковые файлы модов в разных сборках можно объединить жёсткими ссылками — только по команде пользователя.
//! Файлы остаются на своих местах, но на диске хранятся один раз. Программа обновляет мод, записывая новый файл
//! (а старый уходит в бэкап), поэтому обновление в одной сборке другие не затрагивает.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::cache::ScanCache;
use crate::config::Profile;
use crate::content::Content;
use crate::maintenance::file_id;
use crate::scan;

/// Мод одной сборки.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub pack: String,
    pub name: String,
    pub version: String,
    pub path: PathBuf,
    pub sha1: String,
    pub size: u64,
    pub disabled: bool,
}

/// Моды всех сборок по локальному чтению папок (названия — из кэша прошлых проверок, без сети).
/// Две сборки с одной папкой считаются один раз.
pub fn collect(profiles: &IndexMap<String, Profile>) -> Vec<Row> {
    let mut cache = ScanCache::open_default();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (name, profile) in profiles {
        if profile.mods_path.is_empty() {
            continue;
        }
        let Some(dir) = Content::Mods.path(&profile.game_dir(), None).filter(|d| d.is_dir()) else { continue };
        let key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen.insert(key) {
            continue;
        }
        // Битая папка одной сборки не мешает остальным
        let Ok(entries) = scan::index_content_with(&dir, Content::Mods, cache.as_mut(), &|_| {}) else { continue };
        for e in entries.into_iter().filter(|e| e.has_file() && e.path.is_file()) {
            let size = if e.size > 0 { e.size } else { fs::metadata(&e.path).map(|m| m.len()).unwrap_or(0) };
            rows.push(Row {
                pack: name.clone(),
                name: if e.name.is_empty() { e.file_name.clone() } else { e.name.clone() },
                version: e.current_version().to_string(),
                path: e.path.clone(),
                sha1: e.sha1.clone(),
                size,
                disabled: e.disabled,
            });
        }
    }
    rows
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// [(название мода, строки по сборкам)] — по названию или имени файла; самые распространённые первыми.
pub fn search<'a>(rows: &'a [Row], query: &str) -> Vec<(String, Vec<&'a Row>)> {
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    let mut groups: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for row in rows {
        let text = format!("{} {}", row.name, file_name(&row.path)).to_lowercase();
        if words.iter().all(|w| text.contains(w.as_str())) {
            groups.entry(row.name.clone()).or_default().push(row);
        }
    }
    let mut out: Vec<(String, Vec<&Row>)> = groups.into_iter().collect();
    out.sort_by_cached_key(|(name, items)| {
        let packs: HashSet<&str> = items.iter().map(|r| r.pack.as_str()).collect();
        (std::cmp::Reverse(packs.len()), name.to_lowercase())
    });
    out
}

/// Файл группы одинаковых: строка и номер файла на диске.
#[derive(Debug, Clone)]
pub struct Linked {
    pub row: Row,
    pub id: u64,
}

fn physical(group: &[Linked]) -> usize {
    group.iter().map(|l| l.id).collect::<HashSet<_>>().len()
}

/// Одинаковые файлы (по SHA-1) на одном диске, которые ещё не объединены — по группе на содержимое.
pub fn duplicate_groups(rows: &[Row]) -> Vec<Vec<Linked>> {
    let mut by_content: HashMap<(String, u32), Vec<Linked>> = HashMap::new();
    for row in rows.iter().filter(|r| !r.sha1.is_empty()) {
        if let Some((volume, id)) = file_id(&row.path) {
            by_content.entry((row.sha1.clone(), volume)).or_default().push(Linked { row: row.clone(), id });
        }
    }
    let mut groups: Vec<Vec<Linked>> = by_content.into_values().filter(|g| physical(g) > 1).collect();
    groups.sort_by(|a, b| a[0].row.name.to_lowercase().cmp(&b[0].row.name.to_lowercase()));
    groups
}

/// Лишние физические копии во всех группах.
pub fn extra_files(groups: &[Vec<Linked>]) -> usize {
    groups.iter().map(|g| physical(g) - 1).sum()
}

/// Сколько байт освободит объединение: каждый лишний физический файл группы.
pub fn savings(groups: &[Vec<Linked>]) -> u64 {
    groups.iter().map(|g| g[0].row.size * (physical(g) as u64 - 1)).sum()
}

/// Заменяет копии жёсткими ссылками на первый файл группы. (объединено, ошибки).
pub fn link_group(group: &[Linked]) -> (usize, Vec<String>) {
    let source = &group[0];
    let mut linked = 0;
    let mut errors = Vec::new();
    let mut done: HashSet<u64> = HashSet::from([source.id]);
    for item in &group[1..] {
        if item.id == source.id {
            continue;
        }
        let mut temp = item.row.path.clone().into_os_string();
        temp.push(".modupdater-link");
        let temp = PathBuf::from(temp);
        let _ = fs::remove_file(&temp);
        // Занятый файл (игра запущена) — ошибка, файл остаётся как был
        let result = fs::hard_link(&source.row.path, &temp).and_then(|_| fs::rename(&temp, &item.row.path));
        match result {
            Ok(()) => {
                if done.insert(item.id) {
                    linked += 1;
                }
            }
            Err(e) => {
                let _ = fs::remove_file(&temp);
                errors.push(format!("{}: {} — {e}", item.row.pack, file_name(&item.row.path)));
            }
        }
    }
    (linked, errors)
}

/// Объединяет все группы. (объединено файлов, освобождено байт, ошибки).
pub fn link_all(groups: &[Vec<Linked>]) -> (usize, u64, Vec<String>) {
    let (mut total, mut freed, mut errors) = (0, 0, Vec::new());
    for group in groups {
        let (linked, group_errors) = link_group(group);
        total += linked;
        freed += linked as u64 * group[0].row.size;
        errors.extend(group_errors);
    }
    (total, freed, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pack: &str, name: &str, path: &Path, sha1: &str) -> Row {
        let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Row { pack: pack.into(), name: name.into(), version: "1".into(), path: path.into(), sha1: sha1.into(), size, disabled: false }
    }

    #[test]
    fn search_groups_by_name_most_common_first() {
        let p = Path::new("x.jar");
        let rows = [row("A", "Sodium", p, ""), row("B", "Sodium", p, ""), row("A", "Lithium", p, ""), row("B", "Iris", Path::new("iris-1.jar"), "")];
        let found = search(&rows, "");
        assert_eq!(found[0].0, "Sodium");
        assert_eq!(found[0].1.len(), 2);
        let found = search(&rows, "IRIS-1");
        assert_eq!(found.len(), 1);
        assert!(search(&rows, "nothing").is_empty());
    }

    /// Сборки этого компьютера, только чтение (`cargo test -- --ignored`).
    #[test]
    #[ignore]
    fn live_collect() {
        let config = crate::config::Config::load();
        let rows = collect(&config.profiles);
        let groups = duplicate_groups(&rows);
        println!("модов {}, групп {}, лишних {}, места {}", rows.len(), groups.len(), extra_files(&groups), savings(&groups));
        println!("{:?}", search(&rows, "").iter().take(3).map(|(n, r)| (n, r.len())).collect::<Vec<_>>());
    }

    #[test]
    fn links_identical_files_once() {
        let dir = std::env::temp_dir().join(format!("mmu-allpacks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for pack in ["a", "b", "c"] {
            fs::create_dir_all(dir.join(pack)).unwrap();
            fs::write(dir.join(pack).join("mod.jar"), b"same bytes").unwrap();
        }
        fs::write(dir.join("c").join("other.jar"), b"different").unwrap();
        let rows: Vec<Row> = ["a", "b", "c"].iter().map(|p| row(p, "Mod", &dir.join(p).join("mod.jar"), "h1")).chain([row("c", "Other", &dir.join("c").join("other.jar"), "h2")]).collect();
        let groups = duplicate_groups(&rows);
        assert_eq!(groups.len(), 1);
        assert_eq!(extra_files(&groups), 2);
        assert_eq!(savings(&groups), 20);
        let (linked, freed, errors) = link_all(&groups);
        assert_eq!((linked, freed), (2, 20), "{errors:?}");
        assert_eq!(fs::read(dir.join("b").join("mod.jar")).unwrap(), b"same bytes");
        assert!(duplicate_groups(&rows).is_empty(), "после объединения повторять нечего");
        assert!(!dir.join("b").join("mod.jar.modupdater-link").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
