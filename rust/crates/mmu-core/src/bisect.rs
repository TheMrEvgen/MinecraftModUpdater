//! Поиск проблемного мода делением пополам (перенос `bisect_session.py`, тот же формат в `profile["bisect"]`).
//!
//! На каждом шаге выключается половина подозреваемых — вместе с модами, которым они нужны (иначе игра упадёт
//! из-за недостающей зависимости, и результат будет ложным). Пользователь запускает игру и отвечает, осталась ли
//! проблема. Моды называются по имени файла без `.disabled`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

/// names + все моды, которые (через цепочку) требуют что-то из names.
pub fn dependency_closure(names: &[String], requires: &BTreeMap<String, Vec<String>>) -> HashSet<String> {
    let mut result: HashSet<String> = names.iter().cloned().collect();
    loop {
        let before = result.len();
        for (module, deps) in requires {
            if !result.contains(module) && deps.iter().any(|d| result.contains(d)) {
                result.insert(module.clone());
            }
        }
        if result.len() == before {
            return result;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BisectSession {
    /// Где-то среди них виновник
    pub suspects: Vec<String>,
    /// Что было выключено до начала — восстановить в конце
    pub original_disabled: Vec<String>,
    /// Мод → обязательные зависимости (имена файлов)
    pub requires: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub step: usize,
    /// Что выключено на текущем шаге
    #[serde(default)]
    pub disabled_now: Vec<String>,
}

impl BisectSession {
    pub fn start(enabled: &[String], originally_disabled: &[String], requires: BTreeMap<String, BTreeSet<String>>) -> BisectSession {
        let mut suspects = enabled.to_vec();
        suspects.sort();
        let mut original = originally_disabled.to_vec();
        original.sort();
        let requires = requires.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect();
        let mut session = BisectSession { suspects, original_disabled: original, requires, step: 0, disabled_now: Vec::new() };
        session.disabled_now = session.plan();
        session
    }

    pub fn done(&self) -> bool {
        self.suspects.len() <= 1
    }

    pub fn culprit(&self) -> Option<&str> {
        (self.suspects.len() == 1).then(|| self.suspects[0].as_str())
    }

    /// Что выключить на этом шаге: первую половину подозреваемых и зависящие от неё моды.
    pub fn plan(&self) -> Vec<String> {
        let middle = (self.suspects.len() / 2).max(1);
        let suspects: HashSet<&String> = self.suspects.iter().collect();
        let mut candidates: Vec<Vec<String>> = vec![self.suspects[..middle].to_vec(), self.suspects[middle..].to_vec()];
        // Если половина тянет за собой всех подозреваемых (общая библиотека), пробуем другую половину,
        // а затем отдельные моды с самым маленьким «хвостом» зависящих
        let mut singles: Vec<Vec<String>> = self.suspects.iter().map(|s| vec![s.clone()]).collect();
        singles.sort_by_key(|one| dependency_closure(one, &self.requires).len());
        candidates.extend(singles);
        for half in candidates {
            let closure = dependency_closure(&half, &self.requires);
            if !half.is_empty() && !suspects.iter().all(|s| closure.contains(*s)) {
                let mut out: Vec<String> = closure.into_iter().collect();
                out.sort();
                return out;
            }
        }
        let mut out: Vec<String> = dependency_closure(&self.suspects[..1.min(self.suspects.len())], &self.requires).into_iter().collect();
        out.sort();
        out
    }

    /// Проблема осталась — виновник среди включённых; пропала — среди выключенных.
    pub fn answer(&mut self, problem_persists: bool) {
        let disabled: HashSet<&String> = self.disabled_now.iter().collect();
        let remaining: Vec<String> = self.suspects.iter().filter(|s| disabled.contains(s) != problem_persists).cloned().collect();
        // Если ответ противоречив (например, проблема не в модах), не теряем подозреваемых
        self.suspects = if remaining.is_empty() { self.suspects[..1.min(self.suspects.len())].to_vec() } else { remaining };
        self.step += 1;
        self.disabled_now = if self.done() { Vec::new() } else { self.plan() };
    }

    pub fn steps_left(&self) -> usize {
        let (mut n, mut steps) = (self.suspects.len(), 0);
        while n > 1 {
            n = n.div_ceil(2);
            steps += 1;
        }
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn finds_culprit() {
        let mods = names(&["a.jar", "b.jar", "c.jar", "d.jar", "e.jar"]);
        let culprit = "d.jar";
        let mut session = BisectSession::start(&mods, &[], BTreeMap::new());
        let mut guard = 0;
        while !session.done() {
            let enabled_has_culprit = !session.disabled_now.iter().any(|d| d == culprit);
            session.answer(enabled_has_culprit);
            guard += 1;
            assert!(guard < 10);
        }
        assert_eq!(session.culprit(), Some(culprit));
        assert_eq!(guard, 3);
    }

    #[test]
    fn dependencies_go_together_and_python_format() {
        // b нужен a: выключая b, выключаем и a
        let requires = BTreeMap::from([("a.jar".to_string(), BTreeSet::from(["b.jar".to_string()]))]);
        let session = BisectSession::start(&names(&["b.jar", "c.jar", "a.jar", "d.jar"]), &names(&["x.jar"]), requires);
        assert_eq!(session.disabled_now, ["a.jar", "b.jar"]);
        let json = serde_json::to_value(&session).unwrap();
        assert_eq!(json["requires"]["a.jar"][0], "b.jar");
        let back: BisectSession = serde_json::from_value(serde_json::json!({
            "suspects": ["a.jar", "b.jar"], "original_disabled": [], "requires": {}, "step": 2, "disabled_now": ["a.jar"]
        }))
        .unwrap();
        assert_eq!(back.steps_left(), 1);
    }
}
