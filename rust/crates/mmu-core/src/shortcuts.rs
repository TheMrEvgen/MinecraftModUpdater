//! Горячие клавиши: действия, сочетания по умолчанию, переназначения пользователя и конфликты
//! (перенос `ui/shortcuts.py`). Сочетание — строка вида «Ctrl+Shift+S»; настройки хранятся в
//! `settings["shortcuts"]` так же, как в Python-версии.

use std::collections::BTreeMap;

use serde_json::Value;



/// (действие, подпись, сочетание по умолчанию)
pub fn actions() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        ("check", tr!("Проверить обновления"), "F5"),
        ("update_all", tr!("Обновить все"), "Ctrl+U"),
        ("palette", tr!("Быстрые команды"), "Ctrl+K"),
        ("search", tr!("Поиск"), "Ctrl+F"),
        ("undo", tr!("Отменить последнее действие"), "Ctrl+Z"),
        ("favorite", tr!("Избранное для выбранного мода"), "Ctrl+D"),
        ("pin", tr!("Закрепить / открепить выбранный мод"), "Ctrl+L"),
        ("disable", tr!("Выключить / включить выбранный мод"), "Ctrl+E"),
        ("note", tr!("Заметка к выбранному моду"), "Ctrl+N"),
        ("catalog", tr!("Открыть каталог"), "Ctrl+2"),
        ("mods", tr!("Открыть список модов"), "Ctrl+1"),
        ("history", tr!("Открыть историю"), "Ctrl+3"),
        ("stats", tr!("Открыть статистику"), "Ctrl+4"),
        ("snapshot", tr!("Создать снимок сборки"), "Ctrl+Shift+S"),
        ("crash", tr!("Разобрать краш игры"), "Ctrl+Shift+C"),
    ]
}

/// Клавиши, занятые списком (их нельзя назначить действиям без Ctrl/Alt).
pub const RESERVED: [&str; 9] = ["Space", "Return", "Enter", "Delete", "Esc", "Left", "Right", "Up", "Down"];

/// Сочетания с учётом переназначений (пустая строка — без сочетания), в порядке [`actions`].
pub fn effective(overrides: Option<&Value>) -> Vec<(&'static str, String)> {
    actions()
        .into_iter()
        .map(|(key, _, default)| {
            let value = overrides.and_then(|o| o.get(key)).and_then(Value::as_str).map(normalize).unwrap_or_else(|| default.to_string());
            (key, value)
        })
        .collect()
}

/// Сочетание → действия, которым оно назначено, если их больше одного.
pub fn conflicts(shortcuts: &[(&'static str, String)]) -> BTreeMap<String, Vec<&'static str>> {
    let mut by: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
    for (key, seq) in shortcuts.iter().filter(|(_, s)| !s.is_empty()) {
        by.entry(normalize(seq)).or_default().push(key);
    }
    by.retain(|_, keys| keys.len() > 1);
    by
}

/// Единый вид: «ctrl + shift + s» → «Ctrl+Shift+S».
pub fn normalize(seq: &str) -> String {
    let parts: Vec<String> = seq.split('+').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    let has = |name: &str| parts.iter().any(|p| p.eq_ignore_ascii_case(name));
    let key = parts
        .iter()
        .rfind(|p| !["ctrl", "control", "alt", "shift", "meta"].contains(&p.to_ascii_lowercase().as_str()))
        .map(|k| key_name(k))
        .unwrap_or_default();
    if key.is_empty() {
        return String::new();
    }
    combo(&key, has("ctrl") || has("control"), has("alt"), has("shift"))
}

fn key_name(key: &str) -> String {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => c.to_uppercase().collect(),
        _ => {
            let mut out: String = key[..1].to_uppercase();
            out.push_str(&key[1..]);
            out
        }
    }
}

fn combo(key: &str, ctrl: bool, alt: bool, shift: bool) -> String {
    let mut out = String::new();
    for (on, name) in [(ctrl, "Ctrl+"), (alt, "Alt+"), (shift, "Shift+")] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(key);
    out
}

/// Буква русской раскладки → клавиша латинской (сочетания работают при любой раскладке).
fn latin(c: char) -> char {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбю";
    const EN: &str = "QWERTYUIOP[]ASDFGHJKL;'ZXCVBNM,.";
    let lower: char = c.to_lowercase().next().unwrap_or(c);
    match RU.chars().position(|r| r == lower) {
        Some(i) => EN.chars().nth(i).unwrap_or(c),
        None => c,
    }
}

/// Сочетание из нажатия: `key` — имя клавиши («F5», «Esc») или напечатанный символ.
/// None — нажат только модификатор.
pub fn from_press(key: &str, ctrl: bool, alt: bool, shift: bool) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let mut chars = key.chars();
    let name = match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_control() => return None,
        (Some(' '), None) => "Space".to_string(),
        (Some(c), None) => latin(c).to_uppercase().collect(),
        _ => key.to_string(),
    };
    Some(combo(&name, ctrl, alt, shift))
}

/// Можно ли назначить сочетание действию.
pub fn assignable(seq: &str) -> bool {
    let has_modifier = seq.starts_with("Ctrl+") || seq.starts_with("Alt+");
    let key = seq.rsplit('+').next().unwrap_or("");
    let function = key.len() > 1 && key.starts_with('F') && key[1..].chars().all(|c| c.is_ascii_digit());
    has_modifier || function || (!RESERVED.contains(&key) && key.chars().count() > 1 && key != "Tab" && key != "Backspace")
}

// ---------------------------------------------------------------------- Быстрые команды

/// Место команды в выдаче: меньше — выше; None — не подходит.
pub fn rank(title: &str, keywords: &str, group: &str, words: &[String]) -> Option<u8> {
    if words.is_empty() {
        return Some(0);
    }
    let title = title.to_lowercase();
    let haystack = format!("{title} {} {}", keywords.to_lowercase(), group.to_lowercase());
    if !words.iter().all(|w| haystack.contains(w.as_str())) {
        return None;
    }
    let first = words[0].as_str();
    Some(if title.starts_with(first) {
        0
    } else if title.split_whitespace().any(|p| p.starts_with(first)) {
        1
    } else if title.contains(first) {
        2
    } else {
        3
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overrides_and_conflicts() {
        let overrides = json!({"check": "ctrl+u", "palette": ""});
        let all = effective(Some(&overrides));
        let get = |k: &str| all.iter().find(|(a, _)| *a == k).map(|(_, s)| s.clone()).unwrap();
        assert_eq!(get("check"), "Ctrl+U");
        assert_eq!(get("palette"), "");
        assert_eq!(get("undo"), "Ctrl+Z");
        let c = conflicts(&all);
        assert_eq!(c.get("Ctrl+U").map(|v| v.len()), Some(2));
    }

    #[test]
    fn presses_independent_of_layout() {
        assert_eq!(from_press("k", true, false, false).as_deref(), Some("Ctrl+K"));
        assert_eq!(from_press("л", true, false, false).as_deref(), Some("Ctrl+K"));
        assert_eq!(from_press("Ы", true, false, true).as_deref(), Some("Ctrl+Shift+S"));
        assert_eq!(from_press("F5", false, false, false).as_deref(), Some("F5"));
        assert_eq!(from_press("\u{8}", false, false, false), None);
        assert_eq!(normalize("shift + ctrl + s"), "Ctrl+Shift+S");
        assert!(assignable("F5"));
        assert!(assignable("Ctrl+K"));
        assert!(!assignable("K"));
        assert!(!assignable("Space"));
    }

    #[test]
    fn rank_prefers_title_start() {
        let w = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        assert_eq!(rank("Обновить все", "", "Действия", &w("обн")), Some(0));
        assert_eq!(rank("Проверить обновления", "", "Действия", &w("обн")), Some(1));
        assert_eq!(rank("Найти моды в каталоге", "modrinth поиск", "Действия", &w("modrinth")), Some(3));
        assert_eq!(rank("Открыть папку", "", "Действия", &w("xyz")), None);
    }
}
