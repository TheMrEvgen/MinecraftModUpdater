//! Modrinth App (перенос `modrinth_app.py`): новая сборка (профиль) прямо в приложении.
//!
//! Профиль — папка `profiles/<имя>` (она же папка игры) и строка в таблице `profiles` базы `app.db`.
//! Схема базы меняется от версии к версии, поэтому столбцы читаются из самой базы: известные заполняются
//! по смыслу, незнакомые обязательные берутся из любого существующего профиля. Профиль записывается
//! «не установленным» — при первом запуске приложение само скачает Minecraft и загрузчик. Пока приложение
//! открыто, базу не трогаем (оно затёрло бы запись). Перед записью — копия базы.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rusqlite::types::Value as Sql;
use rusqlite::{params_from_iter, Connection, OpenFlags};

use crate::process::processes_running;

pub const PROCESSES: &[&str] = &["modrinth app.exe", "modrinth-app.exe", "theseus_gui.exe"];
pub const DB_NAME: &str = "app.db";
const KEEP_BACKUPS: usize = 3;

pub fn roots() -> Vec<PathBuf> {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    vec![appdata.join("ModrinthApp"), appdata.join("com.modrinth.theseus")]
}

/// Папка данных Modrinth App (в ней app.db и profiles) или None, если приложения нет.
pub fn find_root() -> Option<PathBuf> {
    roots().into_iter().find(|r| r.join(DB_NAME).is_file())
}

pub fn running() -> bool {
    processes_running(PROCESSES)
}

/// Forge в Modrinth App записывается с версией игры: «1.20.1-47.2.0».
pub fn loader_version_for_app(loader: Option<&str>, game_version: &str, loader_version: Option<&str>) -> Option<String> {
    let version = loader_version?;
    if loader == Some("forge") && !version.starts_with(&format!("{game_version}-")) {
        Some(format!("{game_version}-{version}"))
    } else {
        Some(version.to_string())
    }
}

/// Профили приложения (только чтение): папка → (название, версия игры, загрузчик, версия загрузчика).
pub fn read_profiles(root: &Path) -> Vec<(String, String, String, String, String)> {
    let Ok(conn) = Connection::open_with_flags(root.join(DB_NAME), OpenFlags::SQLITE_OPEN_READ_ONLY) else { return Vec::new() };
    let Ok(mut statement) = conn.prepare("SELECT path, name, game_version, mod_loader, mod_loader_version FROM profiles") else {
        return Vec::new();
    };
    let text = |row: &rusqlite::Row, i: usize| row.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default();
    statement
        .query_map([], |row| Ok((text(row, 0), text(row, 1), text(row, 2), text(row, 3), text(row, 4))))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

struct Column {
    name: String,
    not_null: bool,
    has_default: bool,
}

fn columns(conn: &Connection) -> Result<Vec<Column>> {
    let mut statement = conn.prepare("PRAGMA table_info(profiles)")?;
    let rows: Vec<Column> = statement
        .query_map([], |row| {
            Ok(Column {
                name: row.get(1)?,
                not_null: row.get::<_, i64>(3)? != 0,
                has_default: row.get::<_, Option<String>>(4)?.is_some(),
            })
        })?
        .flatten()
        .collect();
    if rows.is_empty() {
        bail!(tr!("В базе Modrinth App нет таблицы профилей — версия приложения не поддерживается."));
    }
    Ok(rows)
}

fn known(column: &str, path: &str, name: &str, game: &str, loader: Option<&str>, loader_version: Option<&str>, now: i64) -> Option<Sql> {
    let text = |s: &str| Sql::Text(s.to_string());
    Some(match column {
        "path" => text(path),
        "install_stage" => text("not_installed"),
        "name" => text(name),
        "game_version" => text(game),
        "mod_loader" => text(loader.unwrap_or("vanilla")),
        "mod_loader_version" => loader_version_for_app(loader, game, loader_version).map(Sql::Text).unwrap_or(Sql::Null),
        "groups" | "override_extra_launch_args" | "override_custom_env_vars" => text("[]"),
        "created" | "modified" => Sql::Integer(now),
        "submitted_time_played" | "recent_time_played" => Sql::Integer(0),
        "icon_path" | "linked_project_id" | "linked_version_id" | "locked" | "last_played" | "override_java_path" => Sql::Null,
        _ => return None,
    })
}

fn values(
    conn: &Connection,
    path: &str,
    name: &str,
    game: &str,
    loader: Option<&str>,
    loader_version: Option<&str>,
) -> Result<Vec<(String, Sql)>> {
    let now = chrono::Utc::now().timestamp();
    let mut template: Option<Vec<(String, Sql)>> = None;
    let mut out = Vec::new();
    for column in columns(conn)? {
        if let Some(value) = known(&column.name, path, name, game, loader, loader_version, now) {
            out.push((column.name, value));
        } else if column.not_null && !column.has_default {
            if template.is_none() {
                // Незнакомый обязательный столбец — как у существующего профиля
                let mut statement = conn.prepare("SELECT * FROM profiles LIMIT 1")?;
                let names: Vec<String> = statement.column_names().map(|s| s.to_string()).collect();
                let row = statement
                    .query_row([], |row| (0..names.len()).map(|i| row.get::<_, Sql>(i)).collect::<rusqlite::Result<Vec<Sql>>>())
                    .map_err(|_| anyhow::anyhow!(tr!("Незнакомая версия Modrinth App: создайте в ней любую сборку и повторите.")))?;
                template = Some(names.into_iter().zip(row).collect());
            }
            let value = template.as_ref().and_then(|t| t.iter().find(|(n, _)| *n == column.name)).map(|(_, v)| v.clone());
            out.push((column.name, value.unwrap_or(Sql::Null)));
        }
    }
    Ok(out)
}

fn open(root: &Path) -> Result<Connection> {
    let conn = Connection::open(root.join(DB_NAME)).context(tr!("база Modrinth App не открылась"))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// Можно ли сейчас добавить профиль. Ошибка — почему нет.
pub fn check(root: &Path) -> Result<()> {
    if running() {
        bail!(tr!("Закройте Modrinth App — пока оно открыто, сборку в нём не изменить."));
    }
    let conn = open(root)?;
    values(&conn, "_", "_", "1.21.1", Some("fabric"), Some("0"))?;
    Ok(())
}

fn backup(root: &Path) -> Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%6f");
    let copy = root.join(format!("{DB_NAME}.modupdater-{stamp}.bak"));
    fs::copy(root.join(DB_NAME), &copy)?;
    let prefix = format!("{DB_NAME}.modupdater-");
    let mut old: Vec<PathBuf> = fs::read_dir(root)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().map(|n| n.to_string_lossy()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bak")))
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(KEEP_BACKUPS);
    for path in old.into_iter().take(extra) {
        let _ = fs::remove_file(path);
    }
    Ok(copy)
}

fn folder_name(game_dir: &Path) -> String {
    game_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Записывает профиль для папки `profiles/<имя>`. Возвращает путь копии базы.
pub fn add_profile(
    root: &Path,
    game_dir: &Path,
    name: &str,
    game_version: &str,
    loader: Option<&str>,
    loader_version: Option<&str>,
) -> Result<PathBuf> {
    check(root)?;
    let copy = backup(root)?;
    let conn = open(root)?;
    let values = values(&conn, &folder_name(game_dir), name, game_version, loader, loader_version)?;
    let names: Vec<String> = values.iter().map(|(n, _)| format!("\"{}\"", n.replace('"', "\"\""))).collect();
    let marks = vec!["?"; values.len()].join(", ");
    conn.execute(
        &format!("INSERT INTO profiles ({}) VALUES ({marks})", names.join(", ")),
        params_from_iter(values.into_iter().map(|(_, v)| v)),
    )?;
    Ok(copy)
}

/// Убирает профиль из базы (папку удаляет вызывающий).
pub fn remove_profile(root: &Path, game_dir: &Path) -> Result<()> {
    check(root)?;
    backup(root)?;
    open(root)?.execute("DELETE FROM profiles WHERE path = ?1", [folder_name(game_dir)])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_db(root: &Path, with_row: bool) {
        let conn = Connection::open(root.join(DB_NAME)).unwrap();
        conn.execute_batch(
            "CREATE TABLE profiles (path TEXT PRIMARY KEY NOT NULL, install_stage TEXT NOT NULL, name TEXT NOT NULL,
             game_version TEXT NOT NULL, mod_loader TEXT NOT NULL, mod_loader_version TEXT, groups TEXT NOT NULL,
             created INTEGER NOT NULL, modified INTEGER NOT NULL, mystery TEXT NOT NULL, extra TEXT DEFAULT 'x');",
        )
        .unwrap();
        if with_row {
            conn.execute(
                "INSERT INTO profiles VALUES ('old', 'installed', 'Old', '1.20.1', 'forge', '1.20.1-47.2.0', '[]', 1, 1, 'secret', 'x')",
                [],
            )
            .unwrap();
        }
    }

    #[test]
    fn adds_profile_with_unknown_column() {
        let dir = tempfile::tempdir().unwrap();
        make_db(dir.path(), true);
        add_profile(dir.path(), &dir.path().join("profiles/New Pack"), "New Pack", "1.20.1", Some("forge"), Some("47.2.0")).unwrap();
        let rows = read_profiles(dir.path());
        let new = rows.iter().find(|r| r.0 == "New Pack").unwrap();
        assert_eq!(new.3, "forge");
        assert_eq!(new.4, "1.20.1-47.2.0");
        let conn = Connection::open(dir.path().join(DB_NAME)).unwrap();
        let mystery: String = conn.query_row("SELECT mystery FROM profiles WHERE path='New Pack'", [], |r| r.get(0)).unwrap();
        assert_eq!(mystery, "secret");
        remove_profile(dir.path(), &dir.path().join("profiles/New Pack")).unwrap();
        assert_eq!(read_profiles(dir.path()).len(), 1);
    }

    #[test]
    fn unknown_schema_without_rows_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        make_db(dir.path(), false);
        assert!(add_profile(dir.path(), &dir.path().join("profiles/A"), "A", "1.21.1", None, None).is_err());
    }
}
