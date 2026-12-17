//! Перевод интерфейса. Исходный язык — русский: строка сама служит ключом в словаре `locales/<язык>.json`
//! (тот же формат, что у версии на Python). Чего нет в словаре — показывается по-русски.
//!
//! `tr!("Текст")` даёт `&'static str`, `tr!("Найдено {0} из {1}", a, b)` — `String`.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Язык по умолчанию — русский.
pub const DEFAULT_LANGUAGE: &str = "ru";
/// Ключ словаря с названием языка.
pub const NAME_KEY: &str = "@name";

type Catalog = HashMap<&'static str, &'static str>;

/// Встроенные словари: код языка и JSON.
const BUNDLED: &[(&str, &str)] = &[("en", include_str!("../../../locales/en.json"))];

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static CATALOGS: OnceLock<Vec<Catalog>> = OnceLock::new();

fn catalogs() -> &'static [Catalog] {
    CATALOGS.get_or_init(|| {
        BUNDLED
            .iter()
            .map(|(code, text)| {
                let parsed: HashMap<String, String> = serde_json::from_str(text).unwrap_or_else(|e| panic!("locales/{code}.json: {e}"));
                parsed
                    .into_iter()
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(k, v)| (&*Box::leak(k.into_boxed_str()), &*Box::leak(v.into_boxed_str())))
                    .collect()
            })
            .collect()
    })
}

/// Доступные языки: код и название на этом языке.
pub fn languages() -> Vec<(&'static str, &'static str)> {
    let mut list = vec![(DEFAULT_LANGUAGE, "Русский")];
    for ((code, _), catalog) in BUNDLED.iter().zip(catalogs()) {
        list.push((code, catalog.get(NAME_KEY).copied().unwrap_or(code)));
    }
    list
}

/// Выбрать язык; неизвестный код — русский. Переменная MODUPDATER_LANG важнее настройки.
pub fn set_language(language: &str) {
    let env = std::env::var("MODUPDATER_LANG").ok();
    let wanted = env.as_deref().filter(|l| is_known(l)).unwrap_or(language);
    let index = BUNDLED.iter().position(|(code, _)| *code == wanted).map_or(0, |i| i + 1);
    CURRENT.store(index, Ordering::Relaxed);
}

fn is_known(language: &str) -> bool {
    language == DEFAULT_LANGUAGE || BUNDLED.iter().any(|(code, _)| *code == language)
}

/// Код выбранного языка.
pub fn language() -> &'static str {
    match CURRENT.load(Ordering::Relaxed) {
        0 => DEFAULT_LANGUAGE,
        i => BUNDLED[i - 1].0,
    }
}

/// Перевод строки.
pub fn tr(text: &'static str) -> &'static str {
    match CURRENT.load(Ordering::Relaxed) {
        0 => text,
        i => catalogs()[i - 1].get(text).copied().unwrap_or(text),
    }
}

/// Подстановка {0}, {1}… в переведённый шаблон; {{ и }} — сами скобки.
pub fn format(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(pos) = rest.find(['{', '}']) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if let Some(end) = tail.find('}').filter(|_| tail.starts_with('{')) {
            if let Some(arg) = tail[1..end].parse::<usize>().ok().and_then(|i| args.get(i)) {
                out.push_str(&arg.to_string());
                rest = &tail[end + 1..];
                continue;
            }
        }
        out.push_str(&tail[..1]);
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

/// Русское окончание по числу: 1 мод, 2 мода, 5 модов. В других языках — `one` для 1, иначе `many`.
pub fn plural<'a>(n: u64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    if language() != DEFAULT_LANGUAGE {
        return if n == 1 { one } else { many };
    }
    let (n10, n100) = (n % 10, n % 100);
    if n10 == 1 && n100 != 11 {
        one
    } else if (2..=4).contains(&n10) && !(12..=14).contains(&n100) {
        few
    } else {
        many
    }
}

/// `tr!("Текст")` — перевод; `tr!("Текст {0}", x)` — перевод с подстановкой.
#[macro_export]
macro_rules! tr {
    ($text:literal) => {
        $crate::i18n::tr($text)
    };
    ($text:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::format($crate::i18n::tr($text), &[$(&$arg as &dyn ::std::fmt::Display),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_positional_arguments() {
        assert_eq!(format("{1} и {0} {{x}}", &[&1, &"два"]), "два и 1 {x}");
        assert_eq!(format("без {9} пары", &[&1]), "без {9} пары");
    }

    #[test]
    fn russian_plural() {
        let forms = |n| plural(n, "мод", "мода", "модов");
        assert_eq!([forms(1), forms(3), forms(5), forms(11), forms(21), forms(112)], ["мод", "мода", "модов", "модов", "мод", "модов"]);
    }

    #[test]
    fn bundled_catalogs_parse() {
        assert!(languages().iter().any(|(code, _)| *code == "en"));
    }

    /// Каждая строка в tr!(…) и @tr(…) есть в английском словаре.
    #[test]
    fn every_string_is_translated() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let catalog: HashMap<String, String> = serde_json::from_str(BUNDLED[0].1).unwrap();
        let mut missing = Vec::new();
        for dir in ["mmu-core/src", "mmu-gui/src", "mmu-cli/src", "mmu-gui/ui"] {
            for entry in std::fs::read_dir(root.join(dir)).unwrap() {
                let path = entry.unwrap().path();
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if !matches!(ext, "rs" | "slint") || path.ends_with("i18n.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for marker in ["tr!(\"", "@tr(\""] {
                    for (pos, _) in text.match_indices(marker) {
                        let key = literal(&text[pos + marker.len()..]);
                        if !catalog.get(&key).is_some_and(|v| !v.is_empty()) {
                            missing.push(format!("{}: {key:?}", path.file_name().unwrap().to_string_lossy()));
                        }
                    }
                }
            }
        }
        assert!(missing.is_empty(), "нет перевода:\n{}", missing.join("\n"));
    }

    /// Строковый литерал до закрывающей кавычки, с разбором \n, \" и переноса строки через \.
    fn literal(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('\r') | Some('\n') => {
                        while chars.peek().is_some_and(|c| c.is_whitespace()) {
                            chars.next();
                        }
                    }
                    Some(other) => out.push(other),
                    None => break,
                },
                _ => out.push(c),
            }
        }
        out
    }
}
