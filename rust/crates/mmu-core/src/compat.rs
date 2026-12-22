//! Какие версии Minecraft подходят друг другу (как `game_compat.py`).
//!
//! С 2026 года Minecraft нумеруется «год.выпуск.исправление»: 26.4, 26.4.1, 26.4.2. Исправление не меняет того,
//! на что опираются моды, и авторы часто отмечают сборку мода только «26.4» (на Modrinth — «26.4.x»).
//! Поэтому в сборке 26.4.1 подходят моды для 26.4.1 и для 26.4, а в сборке 26.4 — только для 26.4: мод,
//! собранный под исправление, может требовать именно его. В старой нумерации (1.21.4, 1.21.5…) третья цифра —
//! полноценное обновление, там нужна точная версия.

/// Версии игры, моды для которых подходят сборке: сама версия первой, затем прежние исправления того же выпуска.
pub fn compatible_game_versions(game_version: &str) -> Vec<String> {
    if game_version.is_empty() {
        return Vec::new();
    }
    let parts: Vec<&str> = game_version.split('.').collect();
    let numeric = parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    if !numeric || !(2..=3).contains(&parts.len()) || parts[0] == "1" {
        return vec![game_version.to_string()];
    }
    let base = format!("{}.{}", parts[0], parts[1]);
    let fix: u32 = parts.get(2).and_then(|f| f.parse().ok()).unwrap_or(0);
    let mut out = vec![game_version.to_string()];
    out.extend((1..fix).rev().map(|i| format!("{base}.{i}")));
    if fix > 0 {
        out.push(base);
    }
    out
}

/// Подходит ли сборке файл, отмеченный версиями игры `versions`. Без версии сборки — подходит любой.
pub fn fits_game<S: AsRef<str>>(game_version: &str, versions: &[S]) -> bool {
    if game_version.is_empty() {
        return true;
    }
    let allowed = compatible_game_versions(game_version);
    versions.iter().any(|v| allowed.iter().any(|a| a.eq_ignore_ascii_case(v.as_ref())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotfixes_fit_their_drop() {
        assert_eq!(compatible_game_versions("26.4.1"), ["26.4.1", "26.4"]);
        assert_eq!(compatible_game_versions("26.4.3"), ["26.4.3", "26.4.2", "26.4.1", "26.4"]);
        assert_eq!(compatible_game_versions("26.4"), ["26.4"]);
        assert_eq!(compatible_game_versions("1.21.11"), ["1.21.11"]);
        assert_eq!(compatible_game_versions("26.5-snapshot-1"), ["26.5-snapshot-1"]);
        assert!(compatible_game_versions("").is_empty());
        assert!(fits_game("26.4.1", &["26.4"]) && !fits_game("26.4", &["26.4.1"]));
        assert!(!fits_game("1.21.11", &["1.21.10"]) && fits_game("", &["1.21"]));
    }
}
