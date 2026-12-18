//! Перед «Играть»: подходит ли загрузчик, Java и память; исправления в лаунчере сборки с отменой; обновление
//! загрузчика в сборке лаунчера; автоматический поиск проблемного мода (как `window/game.py` и `window/profiles.py`).

use mmu_core::tr;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mmu_core::config::Profile;
use mmu_core::launch_settings as settings;
use mmu_core::loader_check::{self, Requirement};
use mmu_core::modrinth::Client;
use mmu_core::{background, crash, detect, game, launch, launcher, launchers, loaders, Content, ModEntry};
use serde_json::Value;

use crate::app::{loader_title, post, ui_of, App};
use crate::CrashFix;

/// Сколько минут автопоиск ждёт загрузки игры (настройка `auto_bisect_timeout`).
pub const BISECT_TIMEOUTS: [i64; 5] = [2, 3, 5, 8, 12];

#[derive(Default)]
pub struct LaunchState {
    /// Последняя версия загрузчика по (загрузчик, версия игры); None — не нашлась
    latest: HashMap<(String, String), Option<String>>,
    loader_generation: u64,
    /// (сборка, версия загрузчика, нужная версия): уже предупредили
    loader_warned: HashSet<(String, String, String)>,
    auto: Option<AutoBisect>,
}

/// Шаг автоматического поиска: игра запущена программой, ждём меню или вылета.
struct AutoBisect {
    since: f64,
    seen_running: bool,
    /// Ответ получен — закрываем игру
    stopping: bool,
    status: String,
}

/// Версия загрузчика, на которой стоит сборка: из файла сборки Prism/MultiMC, из папки versions или из настроек.
pub fn current_loader_version(profile: &Profile) -> String {
    let game_dir = profile.game_dir();
    if profile.mods_path.is_empty() {
        return profile.loader_version.clone();
    }
    if let Some(pack) = launcher::pack_file(&game_dir) {
        if let Ok((_, Some(loader), Some(version))) = launcher::versions(&pack) {
            if loader == profile.loader {
                return version;
            }
        }
    }
    if !profile.manual_mode {
        if let Some((_, loader, id)) = detect::best_version(&game_dir) {
            if loader.as_str() == profile.loader {
                if let Some(version) = launchers::loader_version_from_id(loader.as_str(), &id) {
                    return version;
                }
            }
        }
    }
    profile.loader_version.clone()
}

/// Сколько .jar в папке модов (для советов по памяти).
fn mod_count(profile: &Profile) -> usize {
    let Some(dir) = Content::Mods.path(Path::new(&profile.mods_path), None) else { return 0 };
    std::fs::read_dir(dir)
        .map(|read| read.flatten().filter(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".jar")).count())
        .unwrap_or(0)
}

fn signature(issues: &[settings::Issue]) -> Value {
    let mut keys: Vec<String> = issues.iter().map(|i| format!("{}:{}", i.kind, i.value)).collect();
    keys.sort();
    Value::from(keys)
}

/// Вид исправления без уточнения: memory_high → memory.
fn base_kind(kind: &str) -> &str {
    kind.split('_').next().unwrap_or(kind)
}

impl App {
    // ------------------------------------------------------------------ Загрузчик

    fn latest_loader(&self) -> Option<String> {
        let profile = self.config.profile();
        let (game, _) = background::resolve_versions(profile);
        self.launch.latest.get(&(profile.loader.clone(), game)).cloned().flatten()
    }

    /// Версия загрузчика новее текущей, если она есть.
    fn loader_update(&self, current: &str) -> Option<String> {
        self.latest_loader().filter(|latest| !current.is_empty() && loader_check::is_newer(latest, current))
    }

    /// Чип загрузчика в шапке: «Fabric 0.16.9  →  0.17.2».
    pub(crate) fn refresh_loader_chip(&self) {
        let profile = self.config.profile();
        let current = current_loader_version(profile);
        let mut text = loader_title(profile.loader()).to_string();
        if !current.is_empty() {
            text = format!("{text} {current}");
        }
        let update = self.loader_update(&current);
        if let Some(latest) = &update {
            text = format!("{text}  →  {latest}");
        }
        let ui = ui_of(self);
        ui.set_loader_title(text.into());
        ui.set_loader_update(update.is_some());
    }

    /// При открытии сборки: какая версия загрузчика последняя (в фоне, один раз на загрузчик и версию игры).
    pub(crate) fn loader_check_start(&mut self) {
        self.launch.loader_generation += 1;
        self.refresh_loader_chip();
        let profile = self.config.profile().clone();
        let (game, _) = background::resolve_versions(&profile);
        let key = (profile.loader.clone(), game.clone());
        if game.is_empty() || self.launch.latest.contains_key(&key) || current_loader_version(&profile).is_empty() {
            return;
        }
        let generation = self.launch.loader_generation;
        std::thread::spawn(move || {
            let latest = loaders::latest_loader_version(Client::default().agent(), &key.0, &key.1);
            post(move |app| {
                // Сеть недоступна — спросим в следующий раз
                if let Ok(latest) = latest {
                    app.launch.latest.insert(key, latest);
                }
                if generation == app.launch.loader_generation {
                    app.refresh_loader_chip();
                }
            });
        });
    }

    pub fn loader_clicked(&mut self) {
        if self.loader_update(&current_loader_version(self.config.profile())).is_some() {
            self.update_loader_in_launcher(None);
        } else {
            let name = self.config.current_profile.clone();
            self.open_profile_dialog(Some(name));
        }
    }

    /// Новая версия загрузчика в сборке лаунчера. version — не ниже этой (её требуют моды); иначе последняя.
    pub(crate) fn update_loader_in_launcher(&mut self, version: Option<String>) {
        let profile = self.config.profile().clone();
        let name = self.config.current_profile.clone();
        let loader = profile.loader.clone();
        let title = loader_title(profile.loader());
        let old = current_loader_version(&profile);
        let mut new = self.latest_loader().unwrap_or_default();
        if let Some(v) = version.filter(|v| new.is_empty() || loader_check::is_newer(v, &new)) {
            new = v;
        }
        if new.is_empty() {
            return;
        }
        let Some(target) = launcher::target(&profile) else {
            self.toast(&tr!("Обновите {0} до {1} в лаунчере сборки.", title, new), 0);
            return;
        };
        let launcher_title = target.title(&profile);
        let mut text = tr!(
            "Обновить {0} {1} → {2} в сборке {3}?\n\nФайл сборки лаунчера сохраняется — изменение можно отменить.",
            title,
            if old.is_empty() { "?" } else { old.as_str() },
            new,
            launcher_title
        );
        if launcher::launcher_running(&profile) {
            text.push_str(&tr!("\n\n⚠ {0} сейчас открыт — закройте его, иначе при сохранении сборки он может вернуть прежние версии.", launcher_title));
        }
        let (game, _) = background::resolve_versions(&profile);
        self.confirm(tr!("Обновить загрузчик"), &text, tr!("Обновить"), false, move |app| {
            app.toast(tr!("Обновляем загрузчик…"), 0);
            std::thread::spawn(move || {
                let result = launcher::change_versions(Client::default().agent(), &target, &game, &game, &loader, &new, &|_| {});
                post(move |app| match result {
                    Ok(copy) => {
                        app.after_launcher_change(&name, &new);
                        let text = tr!("{0} обновлён до {1} в {2}.", title, new, launcher_title);
                        app.push_toast(&text, 1, tr!("Отменить"), 12, Some(Box::new(move |app: &mut App| app.undo_launcher_change(&name, &target, &copy, &old))));
                    }
                    Err(e) => app.toast(&tr!("Не удалось обновить загрузчик: {0}", format!("{e:#}")), 3),
                });
            });
        });
    }

    pub(crate) fn after_launcher_change(&mut self, name: &str, loader_version: &str) {
        if let Some(profile) = self.config.profiles.get_mut(name) {
            profile.loader_version = loader_version.to_string();
        }
        self.save_config();
        if name == self.config.current_profile {
            self.refresh_loader_chip();
        }
    }

    fn undo_launcher_change(&mut self, name: &str, target: &launcher::Target, copy: &Path, old: &str) {
        if let Err(e) = launcher::undo(target, copy) {
            self.toast(&tr!("Не удалось вернуть: {0}", format!("{e:#}")), 3);
            return;
        }
        self.after_launcher_change(name, old);
        self.toast(tr!("Версии в сборке лаунчера возвращены."), 0);
    }

    /// Моды текущей сборки с файлами (из проверки или прямо из папки).
    pub(crate) fn installed_mods(&self) -> Vec<ModEntry> {
        let entries: Vec<ModEntry> = self.mod_entries().into_iter().filter(|e| e.has_file()).collect();
        if !entries.is_empty() {
            return entries;
        }
        let Some(dir) = Content::Mods.path(Path::new(&self.config.profile().mods_path), None).filter(|d| d.is_dir()) else {
            return entries;
        };
        mmu_core::scan::index_content_with(&dir, Content::Mods, mmu_core::cache::ScanCache::open_default().as_mut(), &|_| {})
            .unwrap_or_default()
    }

    /// Нужен ли установленным модам загрузчик новее текущего (читается из самих модов).
    fn loader_requirement(&self) -> Option<Requirement> {
        let profile = self.config.profile();
        loader_check::check(&self.installed_mods(), &profile.loader, &current_loader_version(profile))
    }

    /// После проверки модов: если они требуют загрузчик новее — сразу предложить обновить (моды читаются в фоне).
    pub(crate) fn check_loader_requirements(&mut self) {
        let profile = self.config.profile().clone();
        let current = current_loader_version(&profile);
        if current.is_empty() {
            return;
        }
        let name = self.config.current_profile.clone();
        let entries = self.installed_mods();
        std::thread::spawn(move || {
            let need = loader_check::check(&entries, &profile.loader, &current);
            post(move |app| app.warn_loader_requirement(need, &name, &current));
        });
    }

    fn warn_loader_requirement(&mut self, need: Option<Requirement>, name: &str, current: &str) {
        let Some(need) = need else { return };
        let profile = self.config.profile().clone();
        if name != self.config.current_profile || current != current_loader_version(&profile) {
            return;
        }
        if !self.launch.loader_warned.insert((name.to_string(), current.to_string(), need.version.clone())) {
            return;
        }
        let text = loader_check::need_text(&need, &profile.loader, current);
        if launcher::target(&profile).is_some() {
            self.toast_with(&text, 2, tr!("Обновить загрузчик"), 30, move |app| app.update_loader_in_launcher(Some(need.version)));
        } else {
            self.push_toast(&format!("{text} {}", tr!("Обновите загрузчик в лаунчере.")), 2, "", 30, None);
        }
    }

    // ------------------------------------------------------------------ Перед запуском

    /// Что программа умеет исправить в лаунчере этой сборки.
    fn fix_available(&self, kind: &str) -> bool {
        let profile = self.config.profile();
        match base_kind(kind) {
            "memory" => settings::memory_fixable(&profile.source),
            "java" => settings::java_fixable(&profile.source),
            "loader" => launcher::target(profile).is_some(),
            _ => false,
        }
    }

    /// «Играть»: сначала загрузчик, потом Java и память — с выбором «исправить», «играть так» или «отмена».
    pub fn play(&mut self) {
        if self.launch.auto.is_some() {
            self.toast(tr!("Идёт автоматический поиск проблемного мода — игру запускает программа"), 2);
            return;
        }
        let profile = self.config.profile().clone();
        let Some(need) = self.loader_requirement() else {
            self.play_settings_check();
            return;
        };
        let text = loader_check::need_text(&need, &profile.loader, &current_loader_version(&profile));
        if launcher::target(&profile).is_some() {
            self.confirm3(
                tr!("Игра не запустится"),
                &text,
                tr!("Обновить загрузчик"),
                tr!("Играть так"),
                move |app| app.update_loader_in_launcher(Some(need.version)),
                |app| app.play_settings_check(),
            );
        } else {
            self.confirm(tr!("Игра не запустится"), &text, tr!("Играть так"), false, |app| app.play_settings_check());
        }
    }

    fn play_settings_check(&mut self) {
        let profile = self.config.profile().clone();
        let issues = settings::check_here(&profile, mod_count(&profile));
        let signature = signature(&issues);
        if issues.is_empty() || profile.extra.get("launch_check_skipped") == Some(&signature) {
            self.launch_game();
            return;
        }
        let fixable: Vec<(&'static str, u64)> = issues
            .iter()
            .filter(|i| !i.fix.is_empty() && self.fix_available(i.kind))
            .map(|i| (if base_kind(i.kind) == "java" { "java" } else { "memory" }, i.value))
            .collect();
        let text = issues.iter().map(|i| format!("• {}", i.text)).collect::<Vec<_>>().join("\n\n");
        // Не спрашивать снова, пока ничего не поменялось
        let skip = move |app: &mut App| {
            app.config.profile_mut().extra.insert("launch_check_skipped".into(), signature);
            app.save_config();
            app.launch_game();
        };
        if fixable.is_empty() {
            self.confirm(tr!("Игра может не запуститься"), &text, tr!("Играть так"), false, skip);
        } else {
            self.confirm3(
                tr!("Игра может не запуститься"),
                &text,
                tr!("Исправить и играть"),
                tr!("Играть так"),
                move |app| {
                    if app.apply_launch_fixes(&fixable) {
                        app.launch_game();
                    }
                },
                skip,
            );
        }
    }

    fn launch_game(&mut self) {
        let profile = self.config.profile().clone();
        self.play_profile(&profile);
    }

    /// fixes — [(вид, значение)]: правит настройки лаунчера, предлагает отменить. false — не получилось.
    fn apply_launch_fixes(&mut self, fixes: &[(&'static str, u64)]) -> bool {
        let profile = self.config.profile().clone();
        if launcher::launcher_running(&profile) {
            self.toast(&tr!("{0} открыт — пока он открыт, новые настройки не подхватятся. Закройте его и повторите.", profile.source_title()), 3);
            return false;
        }
        let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut done = Vec::new();
        for &(kind, value) in fixes {
            let result = if kind == "java" { settings::reset_java(&profile) } else { settings::set_memory(&profile, value) };
            match result {
                Ok(backup) => {
                    backups.push(backup);
                    done.push(if kind == "java" { tr!("Java выбирает лаунчер").to_string() } else { tr!("памяти выделено {0}", settings::format_gb(value)) });
                }
                Err(e) => {
                    for (path, copy) in backups.iter().rev() {
                        let _ = settings::restore(path, copy);
                    }
                    self.toast(&tr!("Не удалось исправить: {0}", format!("{e:#}")), 3);
                    return false;
                }
            }
        }
        self.log(&tr!("Настройки запуска: {0}", done.join(", ")));
        let undo = move |app: &mut App| {
            for (path, copy) in backups.iter().rev() {
                let _ = settings::restore(path, copy);
            }
            app.toast(tr!("Настройки лаунчера возвращены."), 0);
        };
        self.toast_with(&tr!("Готово: {0}.", done.join(", ")), 1, tr!("Отменить"), 12, undo);
        true
    }

    // ------------------------------------------------------------------ Разбор вылета: исправления

    /// Карточки «причина не в модах» с кнопками исправления.
    pub(crate) fn crash_fixes(&self, report: &crash::CrashReport) -> Vec<CrashFix> {
        report
            .diagnosis
            .iter()
            .map(|d| {
                let hint = if d.kind == "loader" { tr!("Выключать моды не нужно — обновите загрузчик.") } else { tr!("Моды тут, скорее всего, ни при чём.") };
                let (label, action) = match d.kind.as_str() {
                    _ if !self.fix_available(&d.kind) => (String::new(), String::new()),
                    "memory" => (tr!("Выделить больше памяти").to_string(), "memory".to_string()),
                    "java" => (tr!("Выбирать Java автоматически").to_string(), "java".to_string()),
                    "loader" if !d.version.is_empty() => (tr!("Обновить загрузчик до {0}", d.version), format!("loader:{}", d.version)),
                    _ => (String::new(), String::new()),
                };
                CrashFix { text: d.text.as_str().into(), hint: hint.into(), label: label.into(), action: action.into() }
            })
            .collect()
    }

    /// Кнопка в разборе вылета: не та Java, не хватило памяти, старый загрузчик.
    pub fn crash_fix(&mut self, action: &str) {
        ui_of(self).set_crash_visible(false);
        if let Some(version) = action.strip_prefix("loader:") {
            self.update_loader_in_launcher(Some(version.to_string()));
            return;
        }
        let profile = self.config.profile().clone();
        match action {
            "java" => {
                self.apply_launch_fixes(&[("java", 0)]);
            }
            "memory" => match settings::memory_after_crash(&profile, mod_count(&profile)) {
                Ok(want) => {
                    self.apply_launch_fixes(&[("memory", want)]);
                }
                Err(text) => self.toast(&text, 3),
            },
            _ => {}
        }
    }

    // ------------------------------------------------------------------ Автоматический поиск проблемного мода

    /// Программа сама запускает игру, только если запуск открывает саму сборку (Prism, MultiMC).
    pub(crate) fn auto_bisect_available(&self) -> bool {
        matches!(self.config.profile().source.as_str(), "prism" | "multimc")
    }

    pub(crate) fn auto_bisect_running(&self) -> bool {
        self.launch.auto.is_some()
    }

    /// Строка состояния автопоиска для баннера.
    pub(crate) fn auto_bisect_status(&self) -> Option<&str> {
        self.launch.auto.as_ref().map(|a| a.status.as_str())
    }

    /// Шаг автопоиска: состояние модов уже применено — запускаем игру и ждём меню или вылета.
    pub(crate) fn start_auto_step(&mut self) {
        if !self.bisect_session().is_some_and(|s| !s.done()) {
            self.launch.auto = None;
            self.refresh_bisect_banner();
            return;
        }
        let profile = self.config.profile().clone();
        self.launch.auto = Some(AutoBisect { since: game::now(), seen_running: false, stopping: false, status: tr!("запускаем игру и ждём главного меню…").to_string() });
        if let Err(e) = launch::launch(&profile) {
            self.launch.auto = None;
            self.toast(&tr!("Не удалось запустить игру: {0}", format!("{e:#}")), 3);
        }
        self.refresh_bisect_banner();
    }

    /// Раз в несколько секунд, пока идёт автопоиск (вместо обычного наблюдения за игрой).
    pub(crate) fn auto_bisect_poll(&mut self, running: bool) {
        let game_dir = self.config.profile().game_dir();
        let timeout = self.config.setting_i64("auto_bisect_timeout", 5).max(1) as f64 * 60.0;
        let Some(auto) = self.launch.auto.as_mut().filter(|a| !a.stopping) else { return };
        auto.seen_running |= running;
        let (since, seen_running) = (auto.since, auto.seen_running);
        let state = game::run_state(&game_dir, since);
        if state.crashed {
            self.auto_answer(true, tr!("вылет ({0})", state.reason));
        } else if state.reached_menu {
            self.auto_answer(false, tr!("игра дошла до меню").to_string());
        } else if seen_running && !running {
            self.auto_answer(true, tr!("игра закрылась, не дойдя до меню").to_string());
        } else if game::now() - since > timeout {
            self.launch.auto = None;
            self.toast(tr!("Игра не загрузилась за отведённое время — ответьте на этот шаг вручную."), 2);
            self.refresh_bisect_banner();
        } else if seen_running {
            auto.status = tr!("игра загружается…").to_string();
            self.refresh_bisect_banner();
        }
    }

    fn auto_answer(&mut self, problem_persists: bool, reason: String) {
        if let Some(auto) = self.launch.auto.as_mut() {
            auto.stopping = true;
            auto.status = tr!("{0}; закрываем игру…", reason);
        }
        let verdict = if problem_persists { tr!("осталась") } else { tr!("пропала") };
        self.log(&tr!("Автопоиск: {0} → проблема {1}", reason, verdict));
        self.refresh_bisect_banner();
        let game_dir = self.config.profile().game_dir();
        let mods = self.mods_dir();
        std::thread::spawn(move || {
            game::stop_game(&game_dir);
            let deadline = Instant::now() + Duration::from_secs(30);
            while mods.as_ref().is_some_and(|m| game::game_running(m)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_secs(1));
            }
            post(move |app| app.auto_next_step(problem_persists));
        });
    }

    fn auto_next_step(&mut self, problem_persists: bool) {
        if self.launch.auto.is_none() {
            return; // Остановлено пользователем
        }
        self.bisect_answer(problem_persists);
        if self.bisect_session().is_some_and(|s| !s.done()) {
            self.start_auto_step();
        } else {
            self.launch.auto = None;
            self.refresh_bisect_banner();
        }
    }

    pub(crate) fn stop_auto_bisect(&mut self, notify: bool) {
        if self.launch.auto.take().is_some() && notify {
            self.toast(tr!("Автоматический поиск остановлен — продолжайте вручную или прервите поиск."), 0);
        }
        self.refresh_bisect_banner();
    }

    // ------------------------------------------------------------------ Настройки

    pub(crate) fn load_game_settings(&self) {
        let ui = ui_of(self);
        ui.set_auto_crash(self.config.setting_bool("auto_crash_analysis", true));
        let timeout = self.config.setting_i64("auto_bisect_timeout", 5);
        ui.set_bisect_timeout_index(BISECT_TIMEOUTS.iter().position(|t| *t == timeout).unwrap_or(2) as i32);
    }

    pub fn set_bisect_timeout(&mut self, index: usize) {
        self.config.set_setting("auto_bisect_timeout", BISECT_TIMEOUTS[index.min(BISECT_TIMEOUTS.len() - 1)]);
        self.save_config();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mmu-launch-check-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn profile(dir: &Path, loader: &str) -> Profile {
        Profile { mods_path: dir.display().to_string(), loader: loader.into(), loader_version: "0.1.0".into(), ..Default::default() }
    }

    #[test]
    fn loader_version_from_prism_pack() {
        let root = temp("pack");
        let game = root.join(".minecraft");
        std::fs::create_dir_all(&game).unwrap();
        let pack = r#"{"components":[{"uid":"net.minecraft","version":"1.21.1"},{"uid":"net.fabricmc.fabric-loader","version":"0.16.9"}],"formatVersion":1}"#;
        std::fs::write(root.join("mmc-pack.json"), pack).unwrap();
        assert_eq!(current_loader_version(&profile(&game, "fabric")), "0.16.9");
        // Другой загрузчик в файле сборки — берём из настроек
        assert_eq!(current_loader_version(&profile(&game, "quilt")), "0.1.0");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loader_version_from_versions_folder() {
        let game = temp("versions");
        let dir = game.join("versions").join("fabric-loader-0.17.2-1.21.1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fabric-loader-0.17.2-1.21.1.json"), r#"{"id":"fabric-loader-0.17.2-1.21.1","inheritsFrom":"1.21.1"}"#).unwrap();
        assert_eq!(current_loader_version(&profile(&game, "fabric")), "0.17.2");
        let mut manual = profile(&game, "fabric");
        manual.manual_mode = true;
        assert_eq!(current_loader_version(&manual), "0.1.0");
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn mods_counted_and_signature_sorted() {
        let game = temp("count");
        let mods = game.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        for name in ["a.jar", "b.JAR", "c.jar.disabled", "readme.txt"] {
            std::fs::write(mods.join(name), b"x").unwrap();
        }
        assert_eq!(mod_count(&profile(&game, "fabric")), 2);
        let issue = |kind: &'static str, value| settings::Issue { kind, text: String::new(), fix: String::new(), value };
        assert_eq!(signature(&[issue("memory", 6144), issue("java", 0)]), serde_json::json!(["java:0", "memory:6144"]));
        assert_eq!(base_kind("memory_high"), "memory");
        let _ = std::fs::remove_dir_all(&game);
    }
}
