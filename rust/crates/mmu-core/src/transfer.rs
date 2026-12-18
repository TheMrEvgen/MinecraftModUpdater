//! Куда ставить сборку и перенос между лаунчерами (перенос `modpack_targets.py` и частей `maintenance.py`).
//!
//! - [`available_launchers`] — лаунчеры на компьютере (Prism, MultiMC, Minecraft Launcher, Modrinth App, CurseForge App);
//! - [`make_target`] — новая сборка в лаунчере; [`prepare_target`] до файлов и [`register_target`] после;
//! - [`transfer`] — перенос сборки в другой лаунчер; [`move_game_dir`] — перенос папки игры;
//! - [`deletion_plan`] / [`delete_pack`] — удаление сборки в Корзину вместе с записями лаунчеров.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::modpack::{self, PackPlan, Target};
use crate::view::format_size;
use crate::{exporters, modrinth_app, official};

/// Куда можно поставить сборку: ключ → название.
pub const LAUNCHER_TITLES: &[(&str, &str)] = &[
    ("prism", "Prism Launcher"),
    ("multimc", "MultiMC"),
    ("official", "Minecraft Launcher"),
    ("modrinth", "Modrinth App"),
    ("curseforge", "CurseForge App"),
];

pub fn launcher_title(kind: &str) -> &'static str {
    LAUNCHER_TITLES.iter().find(|(k, _)| *k == kind).map(|(_, t)| *t).unwrap_or(tr!("папку"))
}

/// Лаунчеры на этом компьютере: (ключ, папка — экземпляров Prism/MultiMC, .minecraft, данных Modrinth App…).
pub fn available_launchers() -> Vec<(String, PathBuf)> {
    let appdata = crate::launchers::appdata();
    let mut out = Vec::new();
    for (key, folder) in [("prism", "PrismLauncher"), ("multimc", "MultiMC")] {
        if appdata.join(folder).is_dir() {
            out.push((key.to_string(), modpack::instances_root(&appdata.join(folder))));
        }
    }
    let minecraft = official::minecraft_dir();
    if minecraft.is_dir() {
        out.push(("official".into(), minecraft));
    }
    if let Some(root) = modrinth_app::find_root() {
        out.push(("modrinth".into(), root));
    }
    let curseforge = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("curseforge").join("minecraft");
    if curseforge.is_dir() {
        out.push(("curseforge".into(), curseforge));
    }
    out
}

/// Новая сборка в лаунчере `kind`; `root` — его папка из [`available_launchers`].
pub fn make_target(kind: &str, root: &Path, name: &str) -> Result<Target> {
    Ok(match kind {
        "prism" | "multimc" => modpack::prism_target(root, name, kind),
        "official" => Target {
            game_dir: modpack::unique_dir(&root.join("modpacks"), name),
            source: "official".into(),
            name: name.into(),
            fresh: true,
            minecraft_dir: Some(root.into()),
            ..Default::default()
        },
        "modrinth" => Target {
            game_dir: modpack::unique_dir(&root.join("profiles"), name),
            source: "modrinth".into(),
            name: name.into(),
            fresh: true,
            modrinth_root: Some(root.into()),
            ..Default::default()
        },
        // Ставим во временную папку и упаковываем в архив для импорта
        "curseforge" => Target {
            game_dir: modpack::unique_dir(&crate::config::data_dir().join("staging"), name),
            source: "curseforge".into(),
            name: name.into(),
            fresh: true,
            curseforge_zip: Some(
                crate::modpack_manual::downloads_folder().join(format!("{} (CurseForge).zip", modpack::safe_name(name))),
            ),
            ..Default::default()
        },
        other => bail!(tr!("Неизвестный лаунчер: {0}", other)),
    })
}

/// Папка игры, в которой лаунчер держит и версии (как .minecraft): туда загрузчик ставится в versions.
pub fn looks_like_launcher_dir(path: &Path) -> bool {
    ["versions", "launcher_profiles.json"].iter().any(|n| path.join(n).exists())
}

/// Свободно на диске, где будет `path`, байт. None — не узнать.
pub fn free_space(path: &Path) -> Option<u64> {
    let mut probe = std::path::absolute(path).ok()?;
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
        }
        let wide: Vec<u16> = probe.as_os_str().encode_wide().chain([0]).collect();
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        // SAFETY: строка с нулём на конце живёт до конца вызова, указатели — на локальные переменные.
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
        (ok != 0).then_some(free)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// До файлов сборки: загрузчик (Minecraft Launcher или папка versions) и экземпляр Prism / MultiMC.
/// Сначала загрузчик: если его не поставить, качать моды незачем. Modrinth App проверяется заранее.
pub fn prepare_target(agent: &ureq::Agent, target: &mut Target, plan: &PackPlan, progress: &dyn Fn(&str)) -> Result<()> {
    if let Some(root) = &target.modrinth_root {
        modrinth_app::check(root)?;
    }
    let loader_dir = target.minecraft_dir.clone().or_else(|| target.loader_here.then(|| target.game_dir.clone()));
    if let (Some(dir), Some(loader)) = (loader_dir, plan.loader.as_deref()) {
        let game = plan.game_version.as_deref().unwrap_or("");
        let Some(version) = plan.loader_version.as_deref() else {
            bail!(tr!("Не удалось узнать версию загрузчика {0} для Minecraft {1}", loader, game));
        };
        target.version_id = official::install_loader(agent, &dir, loader, game, version, progress)?;
    }
    if target.instance_dir.is_some() {
        modpack::write_prism_instance(agent, target, plan)?;
    }
    fs::create_dir_all(&target.game_dir)?;
    Ok(())
}

/// После файлов сборки: новая установка в Minecraft Launcher, профиль в Modrinth App.
pub fn register_target(target: &mut Target, plan: &PackPlan) -> Result<()> {
    let name = if target.name.is_empty() { plan.name.clone() } else { target.name.clone() };
    if let (Some(mc), false) = (&target.minecraft_dir, target.version_id.is_empty()) {
        target.launcher_id = official::add_installation(mc, &name, &target.version_id, &target.game_dir)?.0;
    }
    if let Some(root) = &target.modrinth_root {
        modrinth_app::add_profile(
            root,
            &target.game_dir,
            &name,
            plan.game_version.as_deref().unwrap_or(""),
            plan.loader.as_deref(),
            plan.loader_version.as_deref(),
        )?;
    }
    Ok(())
}

/// Архив для CurseForge App из папки игры (всё — в overrides). Временная папка после этого удаляется.
pub fn pack_for_curseforge(target: &Target, plan: &PackPlan) -> Result<()> {
    let Some(zip) = &target.curseforge_zip else { return Ok(()) };
    let manifest = exporters::curseforge_manifest(
        &plan.name,
        &plan.version,
        plan.game_version.as_deref().unwrap_or(""),
        plan.loader.as_deref().unwrap_or(""),
        plan.loader_version.as_deref().unwrap_or(""),
        &[],
    );
    let mut names: Vec<String> =
        fs::read_dir(&target.game_dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    names.sort();
    let overrides: Vec<(PathBuf, String)> = names.into_iter().map(|n| (target.game_dir.join(&n), n)).collect();
    let result = exporters::write_curseforge_pack(zip, &manifest, &overrides, &|_, _| {});
    let _ = fs::remove_dir_all(&target.game_dir);
    result.map(|_| ())
}

// --- Перенос папки игры ---

/// Служебное лаунчера, а не сборки: версии игры, библиотеки, ресурсы, Java, логи, учётные записи.
pub const LAUNCHER_ITEMS: &[&str] = &[
    "versions", "libraries", "assets", "runtime", "bin", "natives", "webcache", "webcache2", "logs",
    "crash-reports", "debug", ".mixin.out", "modpacks", "treatment_tags.json", "usercache.json", "usernamecache.json",
];

/// Что из папки игры относится к сборке: моды, настройки, миры, ресурспаки, шейдеры и прочее.
pub fn movable_items(source: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(source)
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.retain(|n| {
        let lower = n.to_lowercase();
        !LAUNCHER_ITEMS.contains(&lower.as_str()) && !lower.starts_with("launcher_")
    });
    names.sort();
    names
}

/// Размер файла или папки со всем содержимым, байт.
pub fn folder_size(path: &Path) -> u64 {
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    fs::read_dir(path).map(|d| d.flatten().map(|e| folder_size(&e.path())).sum()).unwrap_or(0)
}

/// Путь для сравнения. Полный вид (без коротких имён вроде `RUNNER~1`) берётся у ближайшей существующей папки,
/// а недостающие части дописываются: у ещё не созданной новой папки и у старой одинаковое написание.
fn norm(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    while !existing.exists() {
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                existing = parent;
            }
            _ => break,
        }
    }
    let mut path = fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
    path.extend(missing.iter().rev());
    path.to_string_lossy().to_lowercase().trim_start_matches(r"\\?\").trim_end_matches(['\\', '/']).to_string()
}

fn inside(path: &Path, parent: &Path) -> bool {
    let (path, parent) = (norm(path), norm(parent));
    path == parent || path.starts_with(&format!("{parent}\\")) || path.starts_with(&format!("{parent}/"))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), &dest).with_context(|| tr!("не копируется {0}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn same_disk(a: &Path, b: &Path) -> bool {
    let drive = |p: &Path| norm(p).chars().take(2).collect::<String>();
    drive(a) == drive(b)
}

/// Переносит сборку из одной папки игры в другую. Совпадающие папки сливаются, одинаковые файлы в новой
/// заменяются. `keep_source` — скопировать, ничего не удаляя в старой. Возвращает перенесённое.
pub fn move_game_dir(source: &Path, target: &Path, keep_source: bool) -> Result<Vec<String>> {
    if !source.is_dir() {
        bail!(tr!("Старой папки сборки нет: {0}", source.display()));
    }
    if inside(target, source) {
        bail!(tr!("Новая папка находится внутри старой — выберите папку вне её."));
    }
    fs::create_dir_all(target)?;
    let items = movable_items(source);
    if keep_source || !same_disk(source, target) {
        // Файлы копируются — нужно место
        let need: u64 = items.iter().map(|n| folder_size(&source.join(n))).sum();
        if let Some(free) = free_space(target).filter(|&free| need > free) {
            bail!(tr!("Не хватает места: сборке нужно {0}, а на диске свободно {1}.", format_size(need), format_size(free)));
        }
    }
    let mut moved = Vec::new();
    for name in items {
        let (src, dst) = (source.join(&name), target.join(&name));
        if inside(target, &src) {
            continue; // Новая папка лежит внутри этого элемента (например, старая папка — .minecraft)
        }
        if src.is_dir() {
            if keep_source || dst.exists() || fs::rename(&src, &dst).is_err() {
                copy_tree(&src, &dst)?;
                if !keep_source {
                    fs::remove_dir_all(&src)?;
                }
            }
        } else if keep_source {
            fs::copy(&src, &dst)?;
        } else {
            if dst.is_file() {
                fs::remove_file(&dst)?;
            }
            if fs::rename(&src, &dst).is_err() {
                fs::copy(&src, &dst)?;
                fs::remove_file(&src)?;
            }
        }
        moved.push(name);
    }
    Ok(moved)
}

/// Переносит сборку из `game_dir` в новую сборку лаунчера `kind` с той же версией игры и загрузчиком.
/// CurseForge App — архив для импорта (старая сборка остаётся на месте). Возвращает новую цель.
#[allow(clippy::too_many_arguments)]
pub fn transfer(
    agent: &ureq::Agent,
    game_dir: &Path,
    kind: &str,
    root: &Path,
    name: &str,
    game_version: &str,
    loader: Option<&str>,
    loader_version: Option<&str>,
    keep_source: bool,
    progress: &dyn Fn(&str),
) -> Result<Target> {
    let mut loader_version = loader_version.filter(|v| !v.is_empty()).map(str::to_string);
    if let (Some(loader), None) = (loader, &loader_version) {
        loader_version = crate::loaders::latest_loader_version(agent, loader, game_version)?;
    }
    let plan = PackPlan {
        name: name.into(),
        game_version: Some(game_version.into()),
        loader: loader.map(str::to_string),
        loader_version,
        ..Default::default()
    };
    let mut target = make_target(kind, root, name)?;
    if let Some(zip) = &target.curseforge_zip {
        progress(tr!("Упаковываем архив для CurseForge App…"));
        let manifest = exporters::curseforge_manifest(
            name,
            "",
            game_version,
            loader.unwrap_or(""),
            plan.loader_version.as_deref().unwrap_or(""),
            &[],
        );
        let overrides: Vec<(PathBuf, String)> = movable_items(game_dir).into_iter().map(|n| (game_dir.join(&n), n)).collect();
        exporters::write_curseforge_pack(zip, &manifest, &overrides, &|_, _| {})?;
        return Ok(target);
    }
    if let Err(e) = prepare_target(agent, &mut target, &plan, progress) {
        let _ = fs::remove_dir_all(target.instance_dir.as_ref().unwrap_or(&target.game_dir)); // Новая папка
        return Err(e);
    }
    progress(if keep_source { tr!("Копируем сборку…") } else { tr!("Переносим сборку…") });
    move_game_dir(game_dir, &target.game_dir, keep_source)?;
    register_target(&mut target, &plan)?;
    Ok(target)
}

// --- Удаление сборки с диска ---

/// Папки, которые нельзя удалять целиком: корень диска, профиль пользователя и его стандартные папки.
fn protected(path: &Path) -> bool {
    let path_n = norm(path);
    if path.parent().is_none() || path_n.len() <= 3 {
        return true;
    }
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    let mut roots: Vec<PathBuf> = vec![home.clone()];
    roots.extend(["Desktop", "Documents", "Downloads", "AppData"].iter().map(|n| home.join(n)));
    for key in ["APPDATA", "LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)", "SystemRoot", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) {
            roots.push(PathBuf::from(v));
        }
    }
    roots.iter().any(|r| !r.as_os_str().is_empty() && norm(r) == path_n)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Deletion {
    /// Что уходит в Корзину
    pub paths: Vec<PathBuf>,
    /// Установка Minecraft Launcher, которую убрать из его списка
    pub official_key: String,
    /// Modrinth App: убрать профиль из его базы
    pub modrinth_root: Option<PathBuf>,
}

/// Что удалить вместе со сборкой. Ошибка — удалять нельзя: общая папка лаунчера или системная папка.
pub fn deletion_plan(profile: &crate::config::Profile) -> Result<Deletion> {
    let game_dir = profile.game_dir();
    if profile.mods_path.is_empty() || !game_dir.is_dir() {
        bail!(tr!("Папки сборки нет на диске — просто уберите её из списка."));
    }
    let source = profile.source.as_str();
    if matches!(source, "prism" | "multimc") {
        let instance = crate::launch::instance_dir(&game_dir);
        if instance.join("mmc-pack.json").is_file() && !protected(&instance) {
            return Ok(Deletion { paths: vec![instance], ..Default::default() });
        }
    }
    let shared = ["versions", "libraries", "launcher_profiles.json"].iter().any(|n| game_dir.join(n).exists());
    if shared || protected(&game_dir) {
        bail!(tr!("«{0}» — общая папка лаунчера (в ней версии игры и, возможно, другие сборки). Её нельзя удалить целиком: \
             уберите сборку из списка, а лишнее удалите вручную.", game_dir.display()));
    }
    let mut deletion = Deletion { paths: vec![game_dir.clone()], ..Default::default() };
    let launcher_id = profile.extra.get("launcher_id").and_then(|v| v.as_str()).unwrap_or("");
    if source == "official" && !launcher_id.is_empty() {
        deletion.official_key = launcher_id.into();
    }
    if source == "modrinth" {
        // <данные>/profiles/<сборка>
        if let Some(root) = game_dir.parent().and_then(Path::parent).filter(|r| r.join(modrinth_app::DB_NAME).is_file()) {
            deletion.modrinth_root = Some(root.into());
        }
    }
    if source == "official" && deletion.official_key.is_empty() && norm(&game_dir) == norm(&official::minecraft_dir()) {
        bail!(tr!("Это папка .minecraft самого лаунчера — удалить её целиком нельзя."));
    }
    Ok(deletion)
}

/// Удаляет сборку по плану: сначала проверка Modrinth App, потом папки в Корзину, потом записи лаунчеров.
pub fn delete_pack(deletion: &Deletion) -> Result<()> {
    if let Some(root) = &deletion.modrinth_root {
        modrinth_app::check(root)?; // Приложение открыто — ничего не трогаем
    }
    for path in &deletion.paths {
        crate::process::to_recycle_bin(path)?;
    }
    if !deletion.official_key.is_empty() {
        official::remove_installation(&official::minecraft_dir(), &deletion.official_key)?;
    }
    if let (Some(root), Some(path)) = (&deletion.modrinth_root, deletion.paths.first()) {
        modrinth_app::remove_profile(root, path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_merges_and_skips_launcher_files() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("old"), dir.path().join("new"));
        fs::create_dir_all(src.join("mods")).unwrap();
        fs::create_dir_all(src.join("versions/1.21.1")).unwrap();
        fs::create_dir_all(dst.join("mods")).unwrap();
        fs::write(src.join("mods/a.jar"), "a").unwrap();
        fs::write(dst.join("mods/b.jar"), "b").unwrap();
        fs::write(src.join("options.txt"), "o").unwrap();
        fs::write(src.join("launcher_accounts.json"), "{}").unwrap();
        let moved = move_game_dir(&src, &dst, false).unwrap();
        assert_eq!(moved, vec!["mods".to_string(), "options.txt".into()]);
        assert!(dst.join("mods/a.jar").is_file() && dst.join("mods/b.jar").is_file());
        assert!(!src.join("mods").exists());
        assert!(src.join("versions").is_dir() && src.join("launcher_accounts.json").is_file());
        assert!(move_game_dir(&dst, &dst.join("inner"), false).is_err());
    }

    #[test]
    fn copy_keeps_source() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("old"), dir.path().join("new"));
        fs::create_dir_all(src.join("config")).unwrap();
        fs::write(src.join("config/x.toml"), "1").unwrap();
        move_game_dir(&src, &dst, true).unwrap();
        assert!(src.join("config/x.toml").is_file() && dst.join("config/x.toml").is_file());
    }

    #[test]
    fn deletion_rules() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir_all(shared.join("versions")).unwrap();
        let profile = crate::config::Profile { mods_path: shared.display().to_string(), ..Default::default() };
        assert!(deletion_plan(&profile).is_err());
        let inst = dir.path().join("instances/Pack");
        fs::create_dir_all(inst.join("minecraft")).unwrap();
        fs::write(inst.join("mmc-pack.json"), "{}").unwrap();
        let profile = crate::config::Profile {
            mods_path: inst.join("minecraft").display().to_string(),
            source: "prism".into(),
            ..Default::default()
        };
        assert_eq!(deletion_plan(&profile).unwrap().paths, vec![inst]);
    }

    #[test]
    fn targets() {
        let dir = tempfile::tempdir().unwrap();
        let t = make_target("official", dir.path(), "My: Pack").unwrap();
        assert_eq!(t.game_dir, dir.path().join("modpacks").join("My_ Pack"));
        assert_eq!(t.minecraft_dir.as_deref(), Some(dir.path()));
        let t = make_target("modrinth", dir.path(), "P").unwrap();
        assert_eq!(t.game_dir, dir.path().join("profiles").join("P"));
        assert!(make_target("x", dir.path(), "P").is_err());
        assert!(free_space(dir.path()).is_some_and(|f| f > 0));
    }
}
