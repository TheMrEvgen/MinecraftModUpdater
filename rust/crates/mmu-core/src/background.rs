//! Проверка обновлений модов во всех сборках без окна — для фоновой проверки из трея (`background_check.py`).

use std::path::Path;

use serde_json::{Map, Value};

use crate::config::{Config, Profile};
use crate::modrinth::Client;
use crate::scan::{self, ScanOptions};
use crate::{detect, Content};

/// Обновления одной сборки.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfileUpdates {
    pub name: String,
    /// Название мода и новая версия
    pub updates: Vec<Update>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub key: String,
    pub name: String,
    pub version: String,
}

impl ProfileUpdates {
    /// «проект:новая версия» — чтобы не напоминать об уже показанном.
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.updates.iter().map(|u| format!("{}:{}", u.key, u.version)).collect();
        keys.sort();
        keys
    }
}

/// Версия игры и загрузчик сборки: из папки versions, если не заданы вручную.
pub fn resolve_versions(profile: &Profile) -> (String, crate::Loader) {
    if !profile.manual_mode {
        if let Some((game, loader, _)) = detect::best_version(&profile.game_dir()) {
            return (game, loader);
        }
    }
    (profile.game_version.clone(), profile.loader())
}

/// Обновления одной сборки; None — проверить нельзя (нет папки или версии игры).
pub fn check_profile(name: &str, profile: &Profile, client: &Client) -> anyhow::Result<Option<ProfileUpdates>> {
    if profile.mods_path.is_empty() {
        return Ok(None);
    }
    let Some(dir) = Content::Mods.path(Path::new(&profile.mods_path), None).filter(|d| d.is_dir()) else {
        return Ok(None);
    };
    let (game_version, loader) = resolve_versions(profile);
    if game_version.is_empty() {
        return Ok(None);
    }
    let options = ScanOptions { game_version, loader, channel: profile.channel(), content: Content::Mods };
    let report = scan::scan(&dir, &options, client, &|_| {})?;
    let updates = report
        .updates()
        .filter(|e| !profile.pinned.contains_key(&e.key()))
        .map(|e| Update {
            key: e.key(),
            name: e.name.clone(),
            version: e.latest.as_ref().map(|v| v.version_number.clone()).unwrap_or_default(),
        })
        .collect();
    Ok(Some(ProfileUpdates { name: name.to_string(), updates }))
}

/// Все сборки по очереди; ошибка одной не мешает остальным. `cancelled` проверяется между сборками.
pub fn check_all(config: &Config, client: &Client, cancelled: &dyn Fn() -> bool, log: &dyn Fn(String)) -> Vec<ProfileUpdates> {
    let mut results = Vec::new();
    for (name, profile) in &config.profiles {
        if cancelled() {
            break;
        }
        match check_profile(name, profile, client) {
            Ok(Some(result)) => results.push(result),
            Ok(None) => {}
            Err(e) => log(tr!("Фоновая проверка «{0}» не удалась: {1}", name, format!("{e:#}"))),
        }
    }
    results
}

/// Сборки, где появились обновления, о которых ещё не сообщали (`settings.notified_updates`).
pub fn new_updates<'a>(results: &'a [ProfileUpdates], notified: Option<&Value>) -> Vec<&'a ProfileUpdates> {
    results
        .iter()
        .filter(|r| {
            let seen: Vec<&str> = notified
                .and_then(|n| n.get(&r.name))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            r.keys().iter().any(|k| !seen.contains(&k.as_str()))
        })
        .collect()
}

/// Что запомнить как показанное: только текущие обновления — если вышла ещё версия, сообщим снова.
pub fn notified_value(results: &[ProfileUpdates]) -> Value {
    let map: Map<String, Value> = results
        .iter()
        .filter(|r| !r.updates.is_empty())
        .map(|r| (r.name.clone(), Value::from(r.keys())))
        .collect();
    Value::Object(map)
}

/// «Сборка»: 3, «Другая»: 1 — для уведомления и подсказки значка.
pub fn summary(results: &[&ProfileUpdates], limit: usize) -> String {
    let with: Vec<_> = results.iter().filter(|r| !r.updates.is_empty()).collect();
    let mut text = with.iter().take(limit).map(|r| tr!("«{0}»: {1}", r.name, r.updates.len())).collect::<Vec<_>>().join(", ");
    if with.len() > limit {
        text.push_str(&tr!(" и ещё {0}", with.len() - limit));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(name: &str, updates: &[(&str, &str)]) -> ProfileUpdates {
        ProfileUpdates {
            name: name.into(),
            updates: updates.iter().map(|(k, v)| Update { key: k.to_string(), name: k.to_string(), version: v.to_string() }).collect(),
        }
    }

    #[test]
    fn announces_only_new_updates() {
        let results = vec![result("A", &[("sodium", "0.6"), ("lithium", "0.14")]), result("B", &[("iris", "1.8")]), result("C", &[])];
        let notified = notified_value(&results[..1]);
        let fresh = new_updates(&results, Some(&notified));
        assert_eq!(fresh.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["B"]);
        // Вышла ещё версия — снова новость
        let newer = vec![result("A", &[("sodium", "0.7"), ("lithium", "0.14")])];
        assert_eq!(new_updates(&newer, Some(&notified)).len(), 1);
        assert!(notified_value(&results).get("C").is_none());
    }

    #[test]
    fn summary_limits_profiles() {
        let results = [result("A", &[("a", "1")]), result("B", &[("b", "1"), ("c", "1")]), result("C", &[("d", "1")])];
        let refs: Vec<&ProfileUpdates> = results.iter().collect();
        assert_eq!(summary(&refs, 2), "«A»: 1, «B»: 2 и ещё 1");
    }
}
