//! Переход сборки на другую версию Minecraft (с готовностью модов и сменой версии в лаунчере)
//! и «Ускорить сборку» — моды оптимизации, которых в сборке нет.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use mmu_core::catalog::{self, Sources};
use mmu_core::content::Content;
use mmu_core::migrate::{self, Candidate, Readiness};
use mmu_core::model::{ModEntry, Status};
use mmu_core::modrinth::{self, Client, Version};
use mmu_core::{launcher, loaders, tr};
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{post, ui_of, App};
use crate::launch_check::current_loader_version;
use crate::maintenance::Choice;
use crate::{ChoiceItem, ChoiceLine};

/// Окно перехода на другую версию игры.
pub(crate) struct Migration {
    profile: String,
    current: String,
    /// Выпуски Minecraft (пусто, пока загружаются)
    versions: Vec<String>,
    entries: Vec<ModEntry>,
    target: String,
    /// Версия каждого мода под `target`, когда проверено
    results: Option<Vec<Option<Version>>>,
    error: String,
    pub(crate) disable: bool,
    preselect: Option<String>,
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn saved_readiness(profile: &mmu_core::config::Profile) -> Option<Readiness> {
    profile.extra.get("readiness").and_then(|v| serde_json::from_value(v.clone()).ok())
}

impl App {
    // ------------------------------------------------------------------ Переход на другую версию

    pub fn migrate_open(&mut self, preselect: Option<String>) {
        let profile = self.config.profile().clone();
        if profile.mods_path.is_empty() || profile.game_version.is_empty() {
            self.toast(tr!("Не удалось определить версию игры или загрузчик — укажите их в настройках сборки."), 2);
            return;
        }
        if self.content != Content::Mods {
            self.set_content(Content::ALL.iter().position(|c| *c == Content::Mods).unwrap_or(0));
        }
        let entries: Vec<ModEntry> = self.mod_entries().into_iter().filter(|e| e.has_file()).collect();
        if entries.is_empty() {
            self.toast(tr!("В сборке нет модов"), 0);
            return;
        }
        if !entries.iter().any(|e| e.project_id.is_some()) {
            self.toast(tr!("Сначала проверьте обновления модов — так программа узнает, откуда они."), 0);
            self.check();
            return;
        }
        let migration = Migration {
            profile: self.config.current_profile.clone(),
            current: profile.game_version.clone(),
            versions: self.maint.releases.clone(),
            entries,
            target: String::new(),
            results: None,
            error: String::new(),
            disable: true,
            preselect,
        };
        let loaded = !migration.versions.is_empty();
        self.show_choice(Choice::Migrate(migration));
        if loaded {
            self.migrate_versions(Ok(self.maint.releases.clone()));
            return;
        }
        std::thread::spawn(move || {
            let result = Client::default().game_versions().map(|list| modrinth::releases(&list));
            post(move |app| app.migrate_versions(result));
        });
    }

    fn migration(&mut self) -> Option<&mut Migration> {
        match self.maint.choice.as_mut() {
            Some(Choice::Migrate(m)) => Some(m),
            _ => None,
        }
    }

    fn rerender_choice(&mut self) {
        if let Some(choice) = self.maint.choice.take() {
            self.show_choice(choice);
        }
    }

    fn migrate_versions(&mut self, result: anyhow::Result<Vec<String>>) {
        if let Ok(list) = &result {
            self.maint.releases.clone_from(list);
        }
        let Some(m) = self.migration() else { return };
        match result {
            Ok(list) if !list.is_empty() => {
                let target = m
                    .preselect
                    .take()
                    .filter(|t| list.contains(t))
                    .or_else(|| list.iter().find(|v| **v != m.current).cloned())
                    .unwrap_or_default();
                m.versions = list;
                m.target = target;
                self.migrate_check();
            }
            Ok(_) => m.error = tr!("Не удалось загрузить версии игры: {0}", "—"),
            Err(e) => m.error = tr!("Не удалось загрузить версии игры: {0}", format!("{e:#}")),
        }
        self.rerender_choice();
    }

    pub(crate) fn migrate_picked(&mut self, index: usize) {
        let Some(m) = self.migration() else { return };
        let Some(target) = m.versions.get(index).cloned() else { return };
        m.target = target;
        self.migrate_check();
        self.rerender_choice();
    }

    fn migrate_check(&mut self) {
        let profile = self.config.profile().clone();
        let Some(m) = self.migration() else { return };
        if m.target.is_empty() {
            return;
        }
        m.results = None;
        m.error.clear();
        let (target, entries) = (m.target.clone(), m.entries.clone());
        std::thread::spawn(move || {
            let result = migrate::check_target(&Sources::default(), &entries, &target, profile.loader(), profile.channel());
            post(move |app| app.migrate_checked(target, result));
        });
    }

    fn migrate_checked(&mut self, target: String, result: anyhow::Result<Vec<Option<Version>>>) {
        let Some(m) = self.migration().filter(|m| m.target == target) else { return };
        match result {
            Ok(results) => m.results = Some(results),
            Err(e) => m.error = tr!("Не удалось проверить: {0}", format!("{e:#}")),
        }
        self.rerender_choice();
    }

    pub(crate) fn migrate_render(&self, m: &Migration) {
        let ui = ui_of(self);
        let profile = self.config.profiles.get(&m.profile).cloned().unwrap_or_default();
        ui.set_cd_caption(tr!("Переход на другую версию Minecraft").into());
        ui.set_cd_text(
            tr!("Сейчас: Minecraft {0} ({1}). Выберите версию — программа проверит, для каких модов уже есть совместимые версии.", m.current, profile.loader)
                .into(),
        );
        ui.set_cd_name_label(SharedString::new());
        ui.set_cd_pick_label(if m.versions.is_empty() { SharedString::new() } else { tr!("Версия игры").into() });
        let picks: Vec<SharedString> = m.versions.iter().map(|v| v.as_str().into()).collect();
        ui.set_cd_picks(ModelRc::new(VecModel::from(picks)));
        ui.set_cd_pick_index(m.versions.iter().position(|v| *v == m.target).map(|i| i as i32).unwrap_or(-1));
        ui.set_cd_error(m.error.as_str().into());
        let title = match &m.results {
            _ if m.versions.is_empty() && m.error.is_empty() => tr!("Загружаем версии игры…").to_string(),
            Some(r) => tr!("Готовы к {0}: {1} из {2}", m.target, r.iter().filter(|v| v.is_some()).count(), r.len()),
            None if m.error.is_empty() => tr!("Проверяем совместимость с {0}…", m.target),
            None => m.profile.clone(),
        };
        ui.set_cd_title(title.into());
        let mut lines = Vec::new();
        let mut items = Vec::new();
        let mut can_go = false;
        if let Some(results) = &m.results {
            let mut rows: Vec<(&ModEntry, &Option<Version>)> = m.entries.iter().zip(results).collect();
            rows.sort_by_key(|(e, v)| (v.is_some(), e.name.to_lowercase()));
            for (e, v) in rows {
                let (text, tone) = match v {
                    Some(v) if migrate::already_fits(e, v) => (tr!("{0}   {1} — уже подходит", e.name, e.current_version()), 1),
                    Some(v) => (format!("{}   {} → {}", e.name, e.current_version(), v.version_number), 1),
                    None => {
                        let reason = if e.project_id.is_none() { tr!("нет в каталогах").to_string() } else { tr!("нет версии под {0}", m.target) };
                        (format!("{}   — {reason}", e.name), 3)
                    }
                };
                lines.push(ChoiceLine { text: text.into(), tone });
            }
            let missing = results.iter().filter(|v| v.is_none()).count();
            if missing > 0 {
                items.push(ChoiceItem {
                    text: tr!("Выключить моды без версии под {0} ({1}) — их можно включить позже", m.target, missing).into(),
                    hint: SharedString::new(),
                    checked: m.disable,
                });
            }
            can_go = missing < results.len() && m.target != m.current;
        }
        ui.set_cd_lines(ModelRc::new(VecModel::from(lines)));
        ui.set_cd_items(ModelRc::new(VecModel::from(items)));
        let note = if launcher::target(&profile).is_some() {
            tr!("Программа обновит моды и предложит сменить версию игры и загрузчика в лаунчере.")
        } else {
            tr!("После перехода смените версию игры и загрузчика в лаунчере — программа обновляет только моды.")
        };
        ui.set_cd_note(note.into());
        let retry = m.results.is_none() && !m.error.is_empty() && !m.versions.is_empty();
        ui.set_cd_ok_text(if retry { tr!("Проверить снова").into() } else { tr!("Перейти на {0}", m.target).into() });
        ui.set_cd_busy(!(can_go || retry));
    }

    pub(crate) fn migrate_go(&mut self, mut m: Migration) {
        let Some(results) = m.results.take() else {
            self.maint.choice = Some(Choice::Migrate(m));
            self.migrate_check();
            self.rerender_choice();
            return;
        };
        if self.config.current_profile != m.profile {
            return self.choice_cancel();
        }
        let blocked = if self.busy {
            Some(tr!("Дождитесь окончания текущей операции."))
        } else if crate::tools::game_running(&self.config.profile().game_dir()) {
            Some(tr!("Игра запущена — закройте её перед переходом."))
        } else {
            None
        };
        if let Some(text) = blocked {
            m.results = Some(results);
            m.error = text.to_string();
            self.maint.choice = Some(Choice::Migrate(m));
            return self.rerender_choice();
        }
        self.choice_cancel();
        self.auto_snapshot("migrate");
        let target = m.target.clone();
        let mut to_install = Vec::new();
        let mut missing = Vec::new();
        for (e, v) in m.entries.into_iter().zip(results) {
            match v {
                // Версия, которая уже стоит и подходит под новую игру, не скачивается повторно
                Some(v) if migrate::already_fits(&e, &v) => {}
                Some(v) => to_install.push(ModEntry { latest: Some(v), status: Status::UpdateAvailable, ..e }),
                None if !e.disabled => missing.push(e),
                None => {}
            }
        }
        if m.disable && !missing.is_empty() {
            for error in self.rename_disabled(&missing, true) {
                self.log(&error);
            }
        }
        let profile = self.config.profile().clone();
        let old_version = profile.game_version.clone();
        let old_loader = current_loader_version(&profile);
        let current = self.config.profile_mut();
        current.game_version.clone_from(&target);
        current.extra.shift_remove("readiness");
        self.save_config();
        ui_of(self).set_game_version(target.as_str().into());
        self.refresh_profiles();
        self.refresh_readiness();
        self.forget_results();
        self.log(&tr!("Переход «{0}» на Minecraft {1}: обновляется {2}, без версии {3}", m.profile, target, to_install.len(), missing.len()));
        if to_install.is_empty() {
            self.check();
        } else {
            self.run_update(to_install, "migrate", false);
        }
        self.migrate_launcher(target, old_version, old_loader);
    }

    /// Предлагает сменить версию игры и загрузчика и в лаунчере сборки.
    fn migrate_launcher(&mut self, target: String, old_version: String, old_loader: String) {
        let profile = self.config.profile().clone();
        let Some(launcher_target) = launcher::target(&profile) else {
            return self.migrate_reminder(&target, &old_version);
        };
        let title = launcher_target.title(&profile);
        let mut text = tr!(
            "Моды обновляются под Minecraft {0}.\n\nСменить версию игры и загрузчика на {0} и в сборке {1}? Файл сборки лаунчера сохраняется — это можно отменить.",
            target,
            title
        );
        if launcher::launcher_running(&profile) {
            text.push_str(&tr!("\n\n⚠ {0} сейчас открыт — закройте его, иначе при сохранении сборки он может вернуть прежние версии.", title));
        }
        let (target2, old2) = (target.clone(), old_version.clone());
        self.confirm_or(
            tr!("Версия в лаунчере"),
            &text,
            tr!("Сменить"),
            move |app| app.migrate_launcher_run(launcher_target, target, old_version, old_loader),
            move |app| app.migrate_reminder(&target2, &old2),
        );
    }

    fn migrate_launcher_run(&mut self, launcher_target: launcher::Target, target: String, old_version: String, old_loader: String) {
        let profile = self.config.profile().clone();
        let name = self.config.current_profile.clone();
        let title = launcher_target.title(&profile);
        let loader = profile.loader.clone();
        self.toast(&tr!("Меняем версию в {0}…", title), 0);
        std::thread::spawn(move || {
            let client = Client::default();
            let loader_version = loaders::latest_loader_version(client.agent(), &loader, &target).ok().flatten().unwrap_or_default();
            let result = launcher::change_versions(client.agent(), &launcher_target, &old_version, &target, &loader, &loader_version, &|_| {});
            post(move |app| match result {
                Ok(copy) => {
                    app.after_launcher_change(&name, &loader_version);
                    let extra = if loader_version.is_empty() { String::new() } else { format!(", {loader} {loader_version}") };
                    let text = tr!("В {0}: Minecraft {1}{2}.", title, target, extra);
                    let undo = move |app: &mut App| app.migrate_launcher_undo(&name, &launcher_target, &copy, &old_version, &old_loader);
                    app.push_toast(&text, 1, tr!("Отменить"), 15, Some(Box::new(undo)));
                }
                Err(e) => app.toast(&tr!("Не удалось сменить версию в лаунчере: {0}. Смените версию на {1} в лаунчере вручную.", format!("{e:#}"), target), 3),
            });
        });
    }

    fn migrate_launcher_undo(&mut self, name: &str, target: &launcher::Target, copy: &std::path::Path, old_version: &str, old_loader: &str) {
        if let Err(e) = launcher::undo(target, copy) {
            self.toast(&tr!("Не удалось вернуть: {0}", format!("{e:#}")), 3);
            return;
        }
        if let Some(profile) = self.config.profiles.get_mut(name) {
            profile.game_version = old_version.to_string();
        }
        self.after_launcher_change(name, old_loader);
        if name == self.config.current_profile {
            ui_of(self).set_game_version(old_version.into());
            self.refresh_profiles();
            self.forget_results();
        }
        self.toast(tr!("Версии в сборке лаунчера возвращены."), 0);
    }

    fn migrate_reminder(&mut self, target: &str, old_version: &str) {
        let text = tr!(
            "Моды обновляются под Minecraft {0}.\n\nСмените версию игры и загрузчика на {1} в лаунчере (в Prism: «Изменить» → «Версия»). Вернуть всё как было можно на странице «История» — там сохранён снимок сборки под {2}.",
            target,
            target,
            old_version
        );
        self.toast_with(&text, 0, tr!("История"), 30, |app| app.page_chosen(2));
    }

    // ------------------------------------------------------------------ Готовность к новой версии

    /// После проверки модов: вышла ли новая версия игры и сколько модов уже готовы к ней.
    pub(crate) fn readiness_check(&mut self) {
        let profile = self.config.profile().clone();
        if profile.mods_path.is_empty() || profile.game_version.is_empty() {
            return;
        }
        if !migrate::needs_check(saved_readiness(&profile).as_ref(), now()) {
            self.refresh_readiness();
            return;
        }
        let name = self.config.current_profile.clone();
        let entries: Vec<ModEntry> = self.mod_entries().into_iter().filter(|e| e.has_file() && !e.sha1.is_empty()).collect();
        let cached = self.maint.releases.clone();
        std::thread::spawn(move || {
            let work = || -> anyhow::Result<(Vec<String>, Option<Readiness>)> {
                let client = Client::default();
                let releases = if cached.is_empty() { modrinth::releases(&client.game_versions()?) } else { cached };
                let Some(target) = migrate::newer_release(&profile.game_version, &releases) else { return Ok((releases, None)) };
                let sources = Sources { modrinth: client, ..Default::default() };
                let results = migrate::check_target(&sources, &entries, &target, profile.loader(), profile.channel())?;
                Ok((releases, Some(Readiness::new(&target, &entries, &results, now()))))
            };
            let result = work();
            post(move |app| app.readiness_done(name, result));
        });
    }

    fn readiness_done(&mut self, name: String, result: anyhow::Result<(Vec<String>, Option<Readiness>)>) {
        let (releases, found) = match result {
            Ok(r) => r,
            Err(e) => return self.log(&tr!("Проверка готовности к новой версии не удалась: {0}", format!("{e:#}"))),
        };
        self.maint.releases = releases;
        let current = self.config.current_profile == name;
        let Some(profile) = self.config.profiles.get_mut(&name) else { return };
        let previous = saved_readiness(profile);
        let mut toast = None;
        match found {
            None => {
                profile.extra.shift_remove("readiness");
            }
            Some(mut r) => {
                r.carry_over(previous.as_ref());
                let same_target = previous.as_ref().is_some_and(|p| p.target == r.target);
                if r.all_ready() && !r.notified_all {
                    r.notified_all = true;
                    r.dismissed = false;
                    toast = Some((tr!("Все моды сборки «{0}» готовы к Minecraft {1}!", name, r.target), 1, tr!("Перейти"), 15, r.target.clone()));
                } else if !same_target {
                    let text = tr!("Вышла Minecraft {0}: готово {1} из {2} модов.", r.target, r.ready, r.total);
                    toast = Some((text, 0, tr!("Подробнее"), 10, r.target.clone()));
                }
                if let Ok(value) = serde_json::to_value(&r) {
                    profile.extra.insert("readiness".into(), value);
                }
            }
        }
        self.save_config();
        if current {
            if let Some((text, tone, label, secs, target)) = toast {
                self.toast_with(&text, tone, label, secs, move |app| app.migrate_open(Some(target)));
            }
            self.refresh_readiness();
        }
    }

    /// Плашка «Вышла Minecraft X — готово N из M модов» над списком.
    pub(crate) fn refresh_readiness(&self) {
        let ui = ui_of(self);
        let profile = self.config.profile();
        let data = saved_readiness(profile).filter(|d| !d.dismissed && self.content == Content::Mods && d.target != profile.game_version);
        let Some(d) = data else {
            ui.set_ready_text(SharedString::new());
            return;
        };
        let rest = if d.missing.is_empty() {
            tr!(" Можно переходить.").to_string()
        } else {
            let mut rest = tr!(" Ещё не готовы: {0}", d.missing.iter().take(4).cloned().collect::<Vec<_>>().join(", "));
            if d.missing.len() > 4 {
                rest.push_str(&tr!(" и ещё {0}", d.missing.len() - 4));
            }
            rest
        };
        ui.set_ready_text(tr!("Вышла Minecraft {0} — готово {1} из {2} модов.{3}", d.target, d.ready, d.total, rest).into());
        ui.set_ready_tone(if d.all_ready() { 1 } else { 0 });
    }

    pub fn readiness_action(&mut self, action: &str) {
        let target = saved_readiness(self.config.profile()).map(|d| d.target);
        match action {
            "migrate-ready" => self.migrate_open(target),
            _ => {
                if let Some(mut d) = saved_readiness(self.config.profile()) {
                    d.dismissed = true;
                    if let Ok(value) = serde_json::to_value(&d) {
                        self.config.profile_mut().extra.insert("readiness".into(), value);
                    }
                    self.save_config();
                }
                self.refresh_readiness();
            }
        }
    }

    // ------------------------------------------------------------------ Ускорить сборку

    pub fn speedup_open(&mut self) {
        if self.busy {
            return;
        }
        let profile = self.config.profile().clone();
        if profile.mods_path.is_empty() || profile.game_version.is_empty() {
            self.toast(tr!("Не удалось определить версию игры или загрузчик — укажите их в настройках сборки."), 2);
            return;
        }
        let entries = self.installed_mods();
        self.toast(tr!("Подбираем моды оптимизации…"), 0);
        std::thread::spawn(move || {
            let result = migrate::speedup_candidates(&Client::default(), &profile.game_version, profile.loader(), &entries);
            post(move |app| app.speedup_found(result));
        });
    }

    fn speedup_found(&mut self, result: anyhow::Result<Vec<Candidate>>) {
        match result {
            Err(e) => self.toast(&tr!("Не удалось подобрать моды оптимизации: {0}", format!("{e:#}")), 3),
            Ok(items) if items.is_empty() => self.toast(tr!("Все подходящие моды оптимизации уже стоят — ускорять нечего."), 1),
            Ok(items) => {
                let checked = vec![true; items.len()];
                self.show_choice(Choice::Speedup { items, checked });
            }
        }
    }

    pub(crate) fn speedup_render(&self, items: &[Candidate], checked: &[bool]) {
        let ui = ui_of(self);
        let profile = self.config.profile();
        ui.set_cd_caption(self.config.current_profile.as_str().into());
        ui.set_cd_title(tr!("Ускорить сборку").into());
        ui.set_cd_text(
            tr!("Моды оптимизации для Minecraft {0} ({1}), которых в сборке ещё нет. Они не меняют игру — только ускоряют её.", profile.game_version, profile.loader)
                .into(),
        );
        ui.set_cd_name_label(SharedString::new());
        ui.set_cd_pick_label(SharedString::new());
        let rows: Vec<ChoiceItem> = items
            .iter()
            .zip(checked)
            .map(|(c, on)| ChoiceItem { text: c.title.as_str().into(), hint: c.why.as_str().into(), checked: *on })
            .collect();
        ui.set_cd_items(ModelRc::new(VecModel::from(rows)));
        ui.set_cd_note(SharedString::new());
        ui.set_cd_ok_text(tr!("Установить").into());
    }

    pub(crate) fn speedup_go(&mut self, items: Vec<Candidate>, checked: Vec<bool>) {
        let ids: Vec<String> = items.iter().zip(&checked).filter(|(_, on)| **on).map(|(c, _)| c.project_id.clone()).collect();
        if ids.is_empty() {
            ui_of(self).set_cd_error(tr!("Отметьте хотя бы один мод.").into());
            self.maint.choice = Some(Choice::Speedup { items, checked });
            return;
        }
        self.choice_cancel();
        self.install_projects(ids);
    }

    /// Ставит несколько проектов с Modrinth в моды сборки: общие зависимости не дублируются.
    pub(crate) fn install_projects(&mut self, ids: Vec<String>) {
        let Some(dir) = self.content_dir_for(Content::Mods) else {
            self.toast(tr!("У сборки не указана папка игры"), 3);
            return;
        };
        let profile = self.config.profile().clone();
        let profile_name = self.config.current_profile.clone();
        let installed = self.installed_ids(Content::Mods);
        self.toast(&tr!("Устанавливаем модов: {0}…", ids.len()), 0);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let dl = self.track(&tr!("Ускорение «{0}»", profile_name), "mods", cancel.clone());
        std::thread::spawn(move || {
            let client = Sources::default();
            let mut seen: HashSet<String> = installed;
            let (mut items, mut names, mut missing) = (Vec::new(), Vec::new(), Vec::new());
            for id in &ids {
                if seen.contains(id) {
                    continue;
                }
                match catalog::resolve(&client, id, &profile.game_version, profile.loader(), profile.channel(), Content::Mods, &seen) {
                    Ok(plan) if !plan.items.is_empty() => {
                        let titles = catalog::titles(&client, &plan);
                        for ((pid, v), title) in plan.items.into_iter().zip(titles) {
                            if seen.insert(pid.clone()) {
                                items.push((pid, v));
                                names.push(title);
                            }
                        }
                    }
                    _ => missing.push(id.clone()),
                }
            }
            let outcomes = mmu_core::downloads::with_job(Some(dl.clone()), || {
                catalog::install(client.modrinth.agent(), &items, &names, &dir, &|_, _, _| {}, &cancel)
            });
            crate::downloads::finish_outcomes(&dl, &outcomes, cancel.load(std::sync::atomic::Ordering::Relaxed));
            post(move |app| {
                let ok: Vec<&str> = names.iter().zip(&outcomes).filter(|(_, o)| o.is_ok()).map(|(n, _)| n.as_str()).collect();
                let failed: Vec<String> = names.iter().zip(&outcomes).filter(|(_, o)| !o.is_ok()).map(|(n, o)| format!("{n} ({o:?})")).collect();
                for ((pid, _), outcome) in items.iter().zip(&outcomes) {
                    if outcome.is_ok() {
                        app.catalog.installed_now.insert((profile_name.clone(), pid.clone()));
                    }
                }
                if failed.is_empty() && missing.is_empty() {
                    app.toast(&tr!("Установлено: {0}", ok.join(", ")), 1);
                } else {
                    let mut bad = failed;
                    bad.extend(missing);
                    app.toast(&tr!("Установлено: {0}. Не удалось: {1}", ok.len(), bad.join(", ")), 3);
                }
                if app.config.current_profile == profile_name {
                    app.forget_results();
                    if app.content == Content::Mods {
                        app.check();
                    }
                }
            });
        });
    }
}
