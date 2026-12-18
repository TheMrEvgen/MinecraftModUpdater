//! Быстрые команды (Ctrl+K), горячие клавиши и их настройка, «Отменить последнее действие» (Ctrl+Z),
//! режим «Минимум».

use std::path::PathBuf;

use mmu_core::content::Content;
use mmu_core::shortcuts;
use mmu_core::{tr, transaction};
use serde_json::{json, Value};
use slint::platform::Key;
use slint::{ModelRc, SharedString, VecModel};

use crate::app::{ui_of, with_app, App};
use crate::{PaletteItem, ShortcutRow};

/// Сколько действий можно отменить подряд
const UNDO_LIMIT: usize = 30;
/// Сколько строк показывать в быстрых командах
const MAX_RESULTS: usize = 60;

type UndoAction = Box<dyn FnOnce(&mut App)>;

struct Command {
    id: String,
    title: String,
    icon: &'static str,
    group: String,
    hint: String,
    keywords: String,
}

#[derive(Default)]
pub struct PaletteState {
    commands: Vec<Command>,
    /// Номера команд в выдаче
    shown: Vec<usize>,
    index: usize,
    /// Действие, которому сейчас назначают сочетание
    capturing: Option<usize>,
    undo: Vec<(String, UndoAction)>,
    undoing: bool,
}

/// Имя клавиши из события Slint: «F5», «Esc»… или напечатанный символ.
fn key_name(text: &str) -> String {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return text.to_string() };
    let named = [
        (Key::F1, "F1"),
        (Key::F2, "F2"),
        (Key::F3, "F3"),
        (Key::F4, "F4"),
        (Key::F5, "F5"),
        (Key::F6, "F6"),
        (Key::F7, "F7"),
        (Key::F8, "F8"),
        (Key::F9, "F9"),
        (Key::F10, "F10"),
        (Key::F11, "F11"),
        (Key::F12, "F12"),
        (Key::Escape, "Esc"),
        (Key::Return, "Return"),
        (Key::Delete, "Delete"),
        (Key::Backspace, "Backspace"),
        (Key::Tab, "Tab"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::Insert, "Insert"),
    ];
    if let Some((_, name)) = named.iter().find(|(k, _)| char::from(*k) == c) {
        return name.to_string();
    }
    let modifiers = [Key::Shift, Key::ShiftR, Key::Control, Key::ControlR, Key::Alt, Key::AltGr, Key::Meta, Key::MetaR];
    if modifiers.iter().any(|k| char::from(*k) == c) {
        return String::new();
    }
    text.to_string()
}

impl App {
    fn shortcut_overrides(&self) -> Option<Value> {
        self.config.settings.get("shortcuts").cloned()
    }

    // ------------------------------------------------------------------ Горячие клавиши

    /// Нажатие в окне (не в диалоге). true — сочетание обработано.
    pub fn key_pressed(&mut self, text: &str, ctrl: bool, alt: bool, shift: bool) -> bool {
        let ui = ui_of(self);
        if ui.get_palette_visible() || self.palette.capturing.is_some() {
            return false;
        }
        let Some(combo) = shortcuts::from_press(&key_name(text), ctrl, alt, shift) else { return false };
        if combo == "Ctrl+P" {
            self.palette_open(); // Привычная альтернатива Ctrl+K
            return true;
        }
        if combo == "Esc" && ui.get_details_visible() {
            self.selected = None;
            self.refresh_rows();
            return true;
        }
        let action = shortcuts::effective(self.shortcut_overrides().as_ref()).into_iter().find(|(_, seq)| *seq == combo).map(|(k, _)| k);
        let Some(action) = action else { return false };
        self.shortcut_action(action);
        true
    }

    fn shortcut_action(&mut self, action: &str) {
        let selected = self.selected.clone();
        match action {
            "check" => {
                self.forget_results();
                self.check();
            }
            "update_all" => self.update(Vec::new()),
            "palette" => self.palette_open(),
            "search" => {
                self.page_chosen(0);
                let ui = ui_of(self);
                ui.set_focus_search(ui.get_focus_search() + 1);
            }
            "undo" => self.undo_last(),
            "favorite" | "pin" | "disable" => match selected {
                Some(file) => self.row_action(&file, action),
                None => self.toast(tr!("Сначала выберите мод в списке."), 0),
            },
            "note" => match selected {
                Some(file) => {
                    self.selected = Some(file);
                    self.refresh_rows();
                    ui_of(self).set_details_visible(true);
                }
                None => self.toast(tr!("Сначала выберите мод в списке."), 0),
            },
            "mods" => self.page_chosen(0),
            "catalog" => self.page_chosen(1),
            "history" => self.page_chosen(2),
            "stats" => self.page_chosen(3),
            "snapshot" => self.snapshot_action("create", -1),
            "crash" => self.crash_open(None),
            _ => {}
        }
    }

    /// Строки настроек «Горячие клавиши» и предупреждение о конфликтах.
    pub(crate) fn refresh_shortcuts(&self) {
        let ui = ui_of(self);
        let overrides = self.shortcut_overrides();
        let current = shortcuts::effective(overrides.as_ref());
        let conflicts = shortcuts::conflicts(&current);
        let titles: Vec<(&str, &str, &str)> = shortcuts::actions();
        let rows: Vec<ShortcutRow> = titles
            .iter()
            .zip(&current)
            .map(|((_, title, default), (_, seq))| ShortcutRow {
                title: (*title).into(),
                combo: seq.as_str().into(),
                conflict: conflicts.contains_key(seq),
                custom: seq != default,
            })
            .collect();
        ui.set_sc_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_sc_capturing(self.palette.capturing.map(|i| i as i32).unwrap_or(-1));
        let text: Vec<String> = conflicts
            .iter()
            .map(|(seq, keys)| {
                let names: Vec<&str> = keys.iter().filter_map(|k| titles.iter().find(|(a, _, _)| a == k).map(|(_, t, _)| *t)).collect();
                format!("{seq} — {}", names.join(", "))
            })
            .collect();
        ui.set_sc_conflicts(if text.is_empty() { SharedString::new() } else { tr!("Одно сочетание у нескольких действий: {0}", text.join("; ")).into() });
        ui.set_minimal_mode(self.config.setting_bool("minimal_mode", false));
    }

    pub fn shortcut_capture_start(&mut self, index: usize) {
        self.palette.capturing = Some(index);
        self.refresh_shortcuts();
    }

    fn set_shortcut(&mut self, index: usize, value: Option<String>) {
        let Some((key, _, _)) = shortcuts::actions().get(index).copied() else { return };
        let mut overrides = self.shortcut_overrides().filter(Value::is_object).unwrap_or_else(|| json!({}));
        if let Some(map) = overrides.as_object_mut() {
            match value {
                Some(seq) => map.insert(key.to_string(), Value::String(seq)),
                None => map.remove(key),
            };
        }
        self.config.set_setting("shortcuts", overrides);
        self.save_config();
    }

    pub fn shortcut_captured(&mut self, index: usize, text: &str, ctrl: bool, alt: bool, shift: bool) {
        let name = key_name(text);
        if name.is_empty() {
            return; // Пока нажат только модификатор
        }
        match name.as_str() {
            "Esc" => {}
            "Backspace" | "Delete" if !ctrl && !alt => self.set_shortcut(index, Some(String::new())),
            _ => {
                let Some(combo) = shortcuts::from_press(&name, ctrl, alt, shift) else { return };
                if !shortcuts::assignable(&combo) {
                    self.toast(tr!("Нужно сочетание с Ctrl или Alt (или клавиша F1–F12)."), 2);
                    return;
                }
                self.set_shortcut(index, Some(combo));
            }
        }
        self.palette.capturing = None;
        self.refresh_shortcuts();
        ui_of(self).invoke_focus_keys();
    }

    pub fn shortcut_reset(&mut self, index: usize) {
        self.set_shortcut(index, None);
        self.refresh_shortcuts();
    }

    pub fn shortcuts_reset_all(&mut self) {
        self.config.set_setting("shortcuts", json!({}));
        self.save_config();
        self.palette.capturing = None;
        self.refresh_shortcuts();
    }

    // ------------------------------------------------------------------ Режим «Минимум»

    pub(crate) fn apply_minimal(&self) {
        ui_of(self).set_minimal(self.config.setting_bool("minimal_mode", false));
    }

    fn toggle_minimal(&mut self) {
        let on = !self.config.setting_bool("minimal_mode", false);
        self.config.set_setting("minimal_mode", on);
        self.save_config();
        self.apply_minimal();
        ui_of(self).set_minimal_mode(on);
    }

    // ------------------------------------------------------------------ Отменить последнее действие

    /// Запоминает, как отменить действие. Во время самой отмены новые записи не добавляются.
    pub(crate) fn push_undo(&mut self, description: &str, action: impl FnOnce(&mut App) + 'static) {
        if self.palette.undoing {
            return;
        }
        self.palette.undo.push((description.to_string(), Box::new(action)));
        let extra = self.palette.undo.len().saturating_sub(UNDO_LIMIT);
        self.palette.undo.drain(..extra);
    }

    pub fn undo_last(&mut self) {
        if self.busy {
            self.toast(tr!("Дождитесь окончания текущей операции."), 2);
            return;
        }
        let Some((description, action)) = self.palette.undo.pop() else {
            self.toast(tr!("Отменять нечего."), 0);
            return;
        };
        self.palette.undoing = true;
        action(self);
        self.palette.undoing = false;
        self.toast(&tr!("Отменено: {0}", description), 1);
    }

    /// Отмена операции с файлами (обновление, удаление): её откат без вопросов.
    pub(crate) fn push_undo_transaction(&mut self, description: &str, dir: PathBuf) {
        let Some(stored) = transaction::list(&dir).into_iter().next() else { return };
        self.push_undo(description, move |app| {
            let errors = transaction::rollback(&dir, &stored);
            if !errors.is_empty() {
                app.toast(&tr!("Откат с ошибками: {0}", errors.join("; ")), 3);
            }
            app.forget_results();
            app.refresh_history();
            app.open_profile();
        });
    }

    // ------------------------------------------------------------------ Быстрые команды

    fn palette_commands(&self) -> Vec<Command> {
        let cmd = |id: &str, title: &str, icon: &'static str, group: &str, hint: &str, keywords: &str| Command {
            id: id.into(),
            title: title.into(),
            icon,
            group: group.into(),
            hint: hint.into(),
            keywords: keywords.into(),
        };
        let keys = shortcuts::effective(self.shortcut_overrides().as_ref());
        let hint = |action: &str| keys.iter().find(|(k, _)| *k == action).map(|(_, s)| s.clone()).unwrap_or_default();
        let act = tr!("Действия");
        let data = tr!("Данные");
        let filters = tr!("Фильтры");
        let look = tr!("Оформление");
        let mut out = vec![
            cmd("check", tr!("Проверить обновления"), "refresh", act, &hint("check"), ""),
            cmd("update_all", tr!("Обновить все"), "download", act, &hint("update_all"), tr!("установить")),
            cmd("catalog", tr!("Найти моды в каталоге"), "compass", act, &hint("catalog"), tr!("modrinth поиск скачать новые")),
            cmd("snapshot", tr!("Создать снимок сборки"), "camera", act, &hint("snapshot"), tr!("бэкап резерв")),
            cmd("all-packs", tr!("Моды во всех сборках"), "layers", act, "", tr!("поиск где стоит место диск одинаковые ссылки")),
            cmd("migrate", tr!("Перейти на другую версию Minecraft"), "trending_up", act, "", tr!("миграция обновить версию игры")),
            cmd("import", tr!("Импортировать строку сборки"), "import", act, "", ""),
            cmd("share", tr!("Поделиться списком модов"), "share", act, "", tr!("экспорт")),
            cmd("server-pack", tr!("Сборка для сервера (.zip)"), "package", act, "", tr!("сервер экспорт хостинг")),
            cmd("curseforge", tr!("Экспорт для CurseForge (.zip)"), "package", act, "", tr!("экспорт curseforge сборка архив")),
            cmd("speedup", tr!("Ускорить сборку"), "flame", act, "", tr!("оптимизация fps лаги sodium производительность")),
            cmd("modpack-check", tr!("Проверить и докачать сборку"), "shield", act, "", tr!("проверка докачать перекачать битые файлы целостность сборка")),
            cmd("transfer", tr!("Перенести в другой лаунчер"), "share", act, "", tr!("перенос prism modrinth curseforge лаунчер")),
            cmd("folder", tr!("Открыть папку"), "folder", act, "", ""),
            cmd("reread", tr!("Перечитать папку"), "refresh", act, "", ""),
            cmd("edit-profile", tr!("Настройки сборки"), "pencil", act, "", ""),
            cmd("add-profile", tr!("Добавить сборку"), "plus", act, "", ""),
            cmd("crash", tr!("Почему упала игра (разбор краша)"), "bug", act, &hint("crash"), tr!("краш вылет crash")),
            cmd("bisect", tr!("Найти проблемный мод перебором"), "scissors", act, "", tr!("бисекция вылет краш")),
            cmd("integrity", tr!("Проверить целостность файлов"), "shield", act, "", tr!("битые")),
            cmd("malware", tr!("Проверить моды на вирусы"), "shield", act, "", tr!("вирус fractureiser безопасность")),
            cmd("undo", tr!("Отменить последнее действие"), "undo", act, &hint("undo"), ""),
            cmd("clone", tr!("Клонировать сборку"), "copy", act, "", ""),
            cmd("settings-export", tr!("Экспорт настроек"), "share", data, "", ""),
            cmd("settings-import", tr!("Импорт настроек"), "import", data, "", ""),
            cmd("prune", tr!("Очистить старые бэкапы"), "trash", data, "", ""),
            cmd("filter:is:fav", tr!("Показать избранные"), "star", filters, "", ""),
            cmd("filter:is:abandoned", tr!("Показать давно не обновлявшиеся"), "alert", filters, "", ""),
            cmd("filter:is:new", tr!("Показать новые обновления"), "sparkles", filters, "", ""),
            cmd("minimal", tr!("Режим «Минимум»: вкл/выкл"), "list", look, "", ""),
            cmd("theme:1", tr!("Тёмная тема"), "moon", look, "", ""),
            cmd("theme:2", tr!("Светлая тема"), "sun", look, "", ""),
            cmd("theme:0", tr!("Тема как в системе"), "settings", look, "", ""),
        ];
        let views = [("list", tr!("Все моды и зависимости")), ("user", tr!("Только мои моды")), ("list_tree", tr!("Дерево с зависимостями"))];
        for (i, (icon, title)) in views.into_iter().enumerate() {
            out.push(cmd(&format!("view:{i}"), &tr!("Вид: {0}", title), icon, tr!("Вид списка"), "", ""));
        }
        let pages = [
            (0, "package", tr!("Моды")),
            (1, "compass", tr!("Каталог")),
            (crate::downloads::PAGE, "download", tr!("Загрузки")),
            (2, "history", tr!("История")),
            (3, "bar_chart", tr!("Статистика")),
            (4, "terminal", tr!("Журнал")),
            (5, "settings", tr!("Настройки")),
        ];
        for (page, icon, title) in pages {
            out.push(cmd(&format!("page:{page}"), &tr!("Открыть: {0}", title), icon, tr!("Страницы"), "", ""));
        }
        let content_icons = ["package", "sparkles", "image", "code"];
        for (i, content) in Content::ALL.iter().enumerate() {
            out.push(cmd(&format!("content:{i}"), &tr!("Вкладка: {0}", content.title()), content_icons.get(i).copied().unwrap_or("list"), tr!("Страницы"), "", ""));
        }
        for (i, (name, p)) in self.config.profiles.iter().enumerate() {
            out.push(cmd(&format!("profile:{i}"), name, "layers", tr!("Сборка"), &format!("{} · {}", p.game_version, p.loader), ""));
        }
        let presets: Vec<String> = self.config.profile().extra.get("presets").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default();
        for name in presets {
            out.push(cmd(&format!("preset:{name}"), &tr!("Набор: {0}", name), "layers", tr!("Наборы модов"), "", ""));
        }
        let group = if self.content == Content::Mods { tr!("Мод").to_string() } else { self.content.title().to_string() };
        let icon = content_icons.get(Content::ALL.iter().position(|c| *c == self.content).unwrap_or(0)).copied().unwrap_or("package");
        for e in self.entries.iter().filter(|e| e.has_file() || e.project_id.is_some()) {
            out.push(cmd(&format!("mod:{}", e.row_key()), &e.name, icon, &group, e.current_version(), e.slug.as_deref().unwrap_or("")));
        }
        out
    }

    pub fn palette_open(&mut self) {
        self.palette.commands = self.palette_commands();
        let ui = ui_of(self);
        ui.set_palette_query(SharedString::new());
        ui.set_palette_visible(true);
        self.palette_filter("");
    }

    pub fn palette_filter(&mut self, query: &str) {
        let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
        let mut ranked: Vec<(u8, usize)> = self
            .palette
            .commands
            .iter()
            .enumerate()
            .filter_map(|(i, c)| shortcuts::rank(&c.title, &c.keywords, &c.group, &words).map(|r| (r, i)))
            .collect();
        ranked.sort_by_key(|(r, i)| (*r, *i));
        self.palette.shown = ranked.into_iter().take(MAX_RESULTS).map(|(_, i)| i).collect();
        self.palette.index = 0;
        self.palette_show();
    }

    fn palette_show(&self) {
        let ui = ui_of(self);
        let items: Vec<PaletteItem> = self
            .palette
            .shown
            .iter()
            .map(|&i| {
                let c = &self.palette.commands[i];
                PaletteItem { title: c.title.as_str().into(), group: c.group.as_str().into(), hint: c.hint.as_str().into(), icon: c.icon.into() }
            })
            .collect();
        ui.set_palette_items(ModelRc::new(VecModel::from(items)));
        ui.set_palette_index(self.palette.index as i32);
    }

    pub fn palette_move(&mut self, delta: i32) {
        let n = self.palette.shown.len();
        if n > 0 {
            self.palette.index = (self.palette.index as i32 + delta).rem_euclid(n as i32) as usize;
            ui_of(self).set_palette_index(self.palette.index as i32);
        }
    }

    pub fn palette_close(&mut self) {
        let ui = ui_of(self);
        ui.set_palette_visible(false);
        ui.invoke_focus_keys();
    }

    pub fn palette_run(&mut self, index: usize) {
        let Some(id) = self.palette.shown.get(index).map(|&i| self.palette.commands[i].id.clone()) else { return };
        self.palette_close();
        let current = self.config.profiles.get_index_of(&self.config.current_profile).unwrap_or(0);
        let more = |app: &mut App, action: &str| ui_of(app).invoke_more(action.into());
        match id.as_str() {
            "check" | "update_all" | "snapshot" | "crash" | "undo" => self.shortcut_action(&id),
            "catalog" => self.page_chosen(1),
            "folder" => self.open_folder(),
            "edit-profile" => self.open_profile_dialog(Some(self.config.current_profile.clone())),
            "add-profile" => self.open_profile_dialog(None),
            "modpack-check" => self.profile_menu(current, "modpack-check"),
            "transfer" => self.profile_menu(current, "transfer"),
            "clone" => self.clone_open(&self.config.current_profile.clone()),
            "settings-export" => self.settings_export(),
            "settings-import" => self.settings_import(),
            "minimal" => self.toggle_minimal(),
            "all-packs" | "migrate" | "import" | "share" | "server-pack" | "curseforge" | "speedup" | "reread" | "bisect" | "integrity" | "malware"
            | "prune" => more(self, &id),
            other => {
                let (kind, value) = other.split_once(':').unwrap_or((other, ""));
                match kind {
                    "filter" => {
                        self.page_chosen(0);
                        ui_of(self).set_query(value.into());
                        self.set_query(value);
                    }
                    "theme" => {
                        self.set_theme(value.parse().unwrap_or(0));
                        if ui_of(self).get_page() == 5 {
                            self.page_chosen(5);
                        }
                    }
                    "view" => {
                        self.page_chosen(0);
                        let index = value.parse().unwrap_or(0);
                        ui_of(self).set_view_index(index as i32);
                        self.set_view(index);
                    }
                    "page" => self.page_chosen(value.parse().unwrap_or(0)),
                    "content" => {
                        self.page_chosen(0);
                        self.set_content(value.parse().unwrap_or(0));
                    }
                    "profile" => {
                        self.page_chosen(0);
                        self.choose_profile(value.parse().unwrap_or(0));
                    }
                    "preset" => {
                        let presets: Vec<String> = self.config.profile().extra.get("presets").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default();
                        if let Some(i) = presets.iter().position(|p| p == value) {
                            self.preset_action("apply", i as i32);
                        }
                    }
                    "mod" => {
                        self.page_chosen(0);
                        self.selected = Some(value.to_string());
                        self.refresh_rows();
                        ui_of(self).set_details_visible(true);
                    }
                    _ => {}
                }
            }
        }
    }
}

pub fn connect(ui: &crate::AppWindow) {
    ui.on_key_pressed(|text, ctrl, alt, shift| with_app(|a| a.key_pressed(&text, ctrl, alt, shift)).unwrap_or(false));
    ui.on_palette_edited(|q| {
        with_app(|a| a.palette_filter(&q));
    });
    ui.on_palette_run(|i| {
        with_app(|a| a.palette_run(i.max(0) as usize));
    });
    ui.on_palette_move(|d| {
        with_app(|a| a.palette_move(d));
    });
    ui.on_palette_close(|| {
        with_app(|a| a.palette_close());
    });
    ui.on_sc_capture_start(|i| {
        with_app(|a| a.shortcut_capture_start(i as usize));
    });
    ui.on_sc_captured(|i, text, ctrl, alt, shift| {
        with_app(|a| a.shortcut_captured(i as usize, &text, ctrl, alt, shift));
    });
    ui.on_sc_reset(|i| {
        with_app(|a| a.shortcut_reset(i as usize));
    });
    ui.on_sc_reset_all(|| {
        with_app(|a| a.shortcuts_reset_all());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_from_slint_events() {
        let text = |k: Key| char::from(k).to_string();
        assert_eq!(key_name(&text(Key::F5)), "F5");
        assert_eq!(key_name(&text(Key::Escape)), "Esc");
        assert_eq!(key_name(&text(Key::Control)), "");
        assert_eq!(key_name("k"), "k");
        assert_eq!(shortcuts::from_press(&key_name("л"), true, false, false).as_deref(), Some("Ctrl+K"));
    }
}
