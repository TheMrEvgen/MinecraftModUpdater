//! Готовые сборки (как `modpack_install.py` и `modpack_targets.py` в Python-версии): чтение .mrpack,
//! куда ставить (новая сборка Prism / MultiMC или папка), скачивание файлов с проверкой хешей и докачкой,
//! распаковка настроек сборки (overrides) и запомненный состав сборки — тот же `ModUpdater_Backups/modpack.json`,
//! что пишет Python-версия, поэтому обновлять и чинить сборку может любая из них.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::hash;
use crate::view::format_size;

pub const STATE_DIR: &str = "ModUpdater_Backups";
pub const STATE_FILE: &str = "modpack.json";
const PRISM_META: &str = "https://meta.prismlauncher.org/v1";
const MINECRAFT_UID: &str = "net.minecraft";
const INTERMEDIARY_UID: &str = "net.fabricmc.intermediary";
const PARALLEL: usize = 4;
const RETRIES: u32 = 3;

/// Ход установки: (готово файлов, всего файлов, строка вида «sodium.jar · 12 МБ из 340 МБ · 4 МБ/с»).
pub type Progress<'a> = &'a (dyn Fn(usize, usize, &str) + Sync);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackFile {
    /// Путь относительно папки игры: mods/x.jar, resourcepacks/y.zip
    pub path: String,
    /// None — автор запретил скачивание программами (CurseForge)
    pub url: Option<String>,
    pub hashes: HashMap<String, String>,
    pub size: u64,
    pub name: String,
    /// Страница файла, если скачать можно только с сайта (CurseForge)
    pub manual_url: String,
    /// Карта (мир CurseForge): скачанный .zip распаковывается в saves, сам архив удаляется
    pub world: bool,
    /// Датапак: лежит в datapacks/ папки игры и копируется во все миры сборки
    pub datapack: bool,
}

/// Класс CurseForge «Worlds» — карты, которые автор сборки положил в неё
pub const CLASS_WORLDS: u64 = 17;
/// Класс CurseForge «Data Packs»
pub const CLASS_DATAPACKS: u64 = 6945;
/// Датапаки сборки: общая папка в папке игры, оттуда — копии в каждый мир
pub const DATAPACKS_DIR: &str = "datapacks";

/// Выпуск сборки в каталоге: файл для скачивания.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackRelease {
    pub url: String,
    pub filename: String,
    pub version: String,
    pub id: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackPlan {
    pub name: String,
    pub version: String,
    pub game_version: Option<String>,
    /// fabric / quilt / forge / neoforge
    pub loader: Option<String>,
    pub loader_version: Option<String>,
    pub files: Vec<PackFile>,
    /// Сам файл сборки (из него распаковываются overrides)
    pub archive: PathBuf,
    /// Папки архива, которые распаковываются в папку игры (позже — важнее)
    pub overrides: Vec<String>,
    pub kind: String,
    pub source: Option<PackRelease>,
    /// Похожие файлы на Modrinth для «только с сайта» (выбирает пользователь): путь в сборке → замена
    pub substitutes: BTreeMap<String, crate::modpack_manual::Substitute>,
    /// Сколько файлов «только с сайта» нашлось на Modrinth теми же самыми
    pub from_modrinth: usize,
}

impl PackPlan {
    pub fn manual(&self) -> Vec<&PackFile> {
        self.files.iter().filter(|f| f.url.is_none()).collect()
    }

    pub fn datapacks(&self) -> Vec<&PackFile> {
        self.files.iter().filter(|f| f.datapack).collect()
    }

    /// Сколько места займёт сборка: файлы, распакованные overrides и карты (архив карты — примерно вдвое).
    pub fn size(&self) -> u64 {
        let files: u64 = self.files.iter().map(|f| if f.world { f.size * 2 } else { f.size }).sum();
        let overrides = File::open(&self.archive)
            .ok()
            .and_then(|f| zip::ZipArchive::new(f).ok())
            .map(|mut zip| {
                (0..zip.len())
                    .filter_map(|i| zip.by_index(i).ok().map(|m| (m.name().to_string(), m.size())))
                    .filter(|(name, _)| self.overrides.iter().any(|p| name.starts_with(p.as_str())))
                    .map(|(_, size)| size)
                    .sum::<u64>()
            })
            .unwrap_or(0);
        files + overrides
    }
}

/// Имя папки или файла без запрещённых в Windows символов.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    let cleaned = cleaned.trim_matches(|c| c == ' ' || c == '.').to_string();
    if cleaned.is_empty() { "Modpack".into() } else { cleaned }
}

/// Путь внутри папки игры без выходов наружу (`..`, абсолютные пути) — иначе None.
pub(crate) fn safe_relative(path: &str) -> Option<PathBuf> {
    let path = path.replace('\\', "/");
    if path.is_empty() || path.starts_with('/') {
        return None;
    }
    let relative = PathBuf::from(&path);
    relative.components().all(|c| matches!(c, Component::Normal(_))).then_some(relative)
}

/// Чтение .mrpack: версия игры, загрузчик, файлы (кроме серверных) и overrides.
pub fn load_mrpack(archive: &Path) -> Result<PackPlan> {
    let file = File::open(archive).with_context(|| tr!("не открывается {0}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file).context(tr!("это не архив .mrpack"))?;
    let mut text = String::new();
    zip.by_name("modrinth.index.json")
        .context(tr!("в архиве нет modrinth.index.json"))?
        .read_to_string(&mut text)?;
    let index: Value = serde_json::from_str(&text).context(tr!("некорректный modrinth.index.json"))?;
    let deps = &index["dependencies"];
    let loader = [("fabric-loader", "fabric"), ("quilt-loader", "quilt"), ("neoforge", "neoforge"), ("forge", "forge")]
        .into_iter()
        .find(|(key, _)| deps.get(key).is_some());
    let mut files = Vec::new();
    for item in index["files"].as_array().context(tr!("в modrinth.index.json нет списка файлов"))? {
        if item["env"]["client"] == "unsupported" {
            continue;
        }
        let Some(url) = item["downloads"].as_array().and_then(|d| d.first()).and_then(Value::as_str) else { continue };
        let path = item["path"].as_str().unwrap_or("").replace('\\', "/");
        if safe_relative(&path).is_none() {
            continue; // Путь за пределы папки игры — не ставим
        }
        let hashes = item["hashes"]
            .as_object()
            .map(|h| h.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
            .unwrap_or_default();
        files.push(PackFile {
            name: path.rsplit('/').next().unwrap_or(&path).to_string(),
            path,
            url: Some(url.to_string()),
            hashes,
            size: item["fileSize"].as_u64().unwrap_or(0),
            ..Default::default()
        });
    }
    Ok(PackPlan {
        name: index["name"].as_str().map(str::to_string).unwrap_or_else(|| file_stem(archive)),
        version: index["versionId"].as_str().unwrap_or("").to_string(),
        game_version: deps["minecraft"].as_str().map(str::to_string),
        loader: loader.map(|(_, l)| l.to_string()),
        loader_version: loader.and_then(|(key, _)| deps[key].as_str().map(str::to_string)),
        files,
        archive: archive.to_path_buf(),
        overrides: vec!["overrides/".into(), "client-overrides/".into()],
        kind: "mrpack".into(),
        ..Default::default()
    })
}

/// Чтение файла сборки: .mrpack (Modrinth) или .zip с manifest.json (CurseForge).
pub fn load_plan(archive: &Path) -> Result<PackPlan> {
    let is_mrpack = archive.extension().is_some_and(|e| e.eq_ignore_ascii_case("mrpack"));
    if is_mrpack {
        return load_mrpack(archive);
    }
    load_curseforge(archive, &crate::curseforge::Client::default())
}

/// manifest.json сборки CurseForge.
pub fn read_curseforge_manifest(archive: &Path) -> Result<Value> {
    let file = File::open(archive).with_context(|| tr!("не открывается {0}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file).context(tr!("это не сборка: файл не архив"))?;
    let mut bytes = Vec::new();
    zip.by_name("manifest.json").context(tr!("это не сборка CurseForge: в архиве нет manifest.json"))?.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let manifest: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).context(tr!("некорректный manifest.json"))?;
    if manifest["manifestType"] != "minecraftModpack" || !manifest["files"].is_array() {
        bail!(tr!("это не сборка CurseForge: нет списка модов в manifest.json"));
    }
    Ok(manifest)
}

/// (версия игры, загрузчик, версия загрузчика): «fabric-0.16.5» → fabric, 0.16.5.
pub fn curseforge_game_info(manifest: &Value) -> (Option<String>, Option<String>, Option<String>) {
    let minecraft = &manifest["minecraft"];
    let loaders = minecraft["modLoaders"].as_array().cloned().unwrap_or_default();
    let primary = loaders.iter().find(|l| l["primary"] == true).or_else(|| loaders.first());
    let id = primary.and_then(|l| l["id"].as_str()).unwrap_or("");
    let (name, version) = id.split_once('-').map(|(n, v)| (n.to_lowercase(), Some(v.to_string()))).unwrap_or((id.to_lowercase(), None));
    let loader = ["fabric", "forge", "neoforge", "quilt"].contains(&name.as_str()).then_some(name);
    (minecraft["version"].as_str().map(str::to_string), loader, version)
}

/// Чтение сборки CurseForge: моды, ресурспаки, шейдеры, карты и датапаки по номерам файлов.
pub fn load_curseforge(archive: &Path, cf: &crate::curseforge::Client) -> Result<PackPlan> {
    use crate::curseforge as c;
    let manifest = read_curseforge_manifest(archive)?;
    if !cf.available() {
        bail!(tr!("Для сборок CurseForge нужна версия программы с поддержкой CurseForge (ключ API)"));
    }
    let (game_version, loader, loader_version) = curseforge_game_info(&manifest);
    let wanted: Vec<(u64, u64)> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["required"].as_bool().unwrap_or(true))
        .filter_map(|f| Some((f["projectID"].as_u64()?, f["fileID"].as_u64()?)))
        .collect();
    let files = cf.files_by_ids(&wanted.iter().map(|(_, f)| *f).collect::<Vec<_>>())?;
    let mods = cf.mods(&wanted.iter().map(|(p, _)| *p).collect::<Vec<_>>())?;
    let mut out = Vec::new();
    for (project, file_id) in wanted {
        let (Some(file), Some(m)) = (files.get(&file_id), mods.get(&project)) else { continue };
        let class = m["classId"].as_u64().unwrap_or(c::CLASS_MODS);
        let folder = match class {
            c::CLASS_MODS => "mods",
            12 => "resourcepacks",
            6552 => "shaderpacks",
            CLASS_WORLDS => "saves",
            CLASS_DATAPACKS => DATAPACKS_DIR,
            _ => continue, // Прочие классы к Minecraft не относятся
        };
        let version = c::to_version(file, Some(m));
        let primary = &version.files[0];
        let name = file["fileName"].as_str().unwrap_or("").to_string();
        let path = format!("{folder}/{name}");
        if name.is_empty() || safe_relative(&path).is_none() {
            continue;
        }
        out.push(PackFile {
            path,
            url: Some(primary.url.clone()).filter(|u| !u.is_empty()),
            hashes: primary.hashes.clone(),
            size: primary.size,
            name: m["name"].as_str().unwrap_or(&name).to_string(),
            manual_url: primary.manual_url.clone(),
            world: class == CLASS_WORLDS,
            datapack: class == CLASS_DATAPACKS,
        });
    }
    let overrides = format!("{}/", manifest["overrides"].as_str().unwrap_or("overrides").trim_matches('/'));
    Ok(PackPlan {
        name: manifest["name"].as_str().map(str::to_string).unwrap_or_else(|| file_stem(archive)),
        version: manifest["version"].as_str().unwrap_or("").to_string(),
        game_version,
        loader,
        loader_version,
        files: out,
        archive: archive.to_path_buf(),
        overrides: vec![overrides],
        kind: "curseforge".into(),
        ..Default::default()
    })
}

/// Распаковывает карту из .zip в saves. Внутри архива мир лежит либо в своей папке (Карта/level.dat), либо прямо
/// в корне — тогда папкой мира становится имя файла карты. Существующие миры не перезаписываются: в них уже могли
/// играть. Возвращает созданные папки миров.
pub fn unpack_world(archive: &Path, saves_dir: &Path, file_name: &str) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(saves_dir)?;
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    let names: Vec<String> = (0..zip.len()).map(|i| zip.by_index(i).map(|m| m.name().replace('\\', "/")).unwrap_or_default()).collect();
    let flat = names.iter().any(|n| n == "level.dat");
    let base = if flat {
        let stem = Path::new(if file_name.is_empty() { archive.file_name().and_then(|n| n.to_str()).unwrap_or("World") } else { file_name })
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        safe_name(&stem)
    } else {
        String::new()
    };
    let mut created: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if name.ends_with('/') || name.is_empty() {
            continue;
        }
        let relative = if flat { format!("{base}/{name}") } else { name.clone() };
        let Some(rel_path) = safe_relative(&relative) else { continue };
        let Some((top, _)) = relative.split_once('/') else { continue }; // Одиночные файлы рядом с мирами не распаковываем
        let top = top.to_string();
        if skipped.contains(&top) {
            continue;
        }
        if !created.contains(&top) {
            if saves_dir.join(&top).exists() {
                skipped.push(top);
                continue;
            }
            created.push(top);
        }
        let dest = saves_dir.join(rel_path);
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut member = zip.by_index(i)?;
        std::io::copy(&mut member, &mut File::create(&dest)?)?;
    }
    Ok(created.into_iter().map(|t| saves_dir.join(t)).collect())
}

/// Миры, скачанные архивами, — распаковать в saves (архив удаляется).
pub fn unpack_worlds(plan: &PackPlan, game_dir: &Path) -> Vec<String> {
    let mut worlds = Vec::new();
    for f in plan.files.iter().filter(|f| f.world) {
        let Some(rel) = safe_relative(&f.path) else { continue };
        let archive = game_dir.join(rel);
        if !archive.is_file() {
            continue;
        }
        let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Ok(created) = unpack_world(&archive, &game_dir.join("saves"), &name) {
            worlds.extend(created.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())));
            let _ = fs::remove_file(&archive);
        }
    }
    worlds
}

/// Кладёт датапаки сборки во все её миры (saves/<мир>/datapacks), где их ещё нет. Возвращает миры.
pub fn spread_datapacks(plan: &PackPlan, game_dir: &Path) -> Vec<String> {
    let names: Vec<String> = plan
        .datapacks()
        .iter()
        .filter_map(|f| f.path.rsplit('/').next().map(str::to_string))
        .filter(|n| game_dir.join(DATAPACKS_DIR).join(n).is_file())
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    let worlds = crate::content::list_worlds(game_dir);
    for world in &worlds {
        let folder = game_dir.join("saves").join(world).join("datapacks");
        let _ = fs::create_dir_all(&folder);
        for name in &names {
            if !folder.join(name).exists() {
                let _ = fs::copy(game_dir.join(DATAPACKS_DIR).join(name), folder.join(name));
            }
        }
    }
    worlds
}

fn file_stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

// --- Файл сборки из каталога ---

/// Выпуски сборки от новых к старым: (файл, релиз ли, версии игры). Сборки CurseForge — с CurseForge
/// (без серверных архивов; если автор запретил скачивание программами, адрес пустой).
pub fn releases(agent: &ureq::Agent, project_id: &str) -> Result<Vec<(PackRelease, bool, Vec<String>)>> {
    if crate::curseforge::is_curseforge(project_id) {
        let cf = crate::curseforge::Client::default();
        let id = crate::curseforge::mod_id(project_id).context(tr!("неверный id сборки"))?;
        let mut files = Vec::new();
        for index in (0..150).step_by(50) {
            let page = cf.files_page(id, index, 50)?;
            let len = page.len();
            files.extend(page.into_iter().filter(|f| f["isServerPack"] != true));
            if len < 50 {
                break;
            }
        }
        files.sort_by(|a, b| b["fileDate"].as_str().unwrap_or("").cmp(a["fileDate"].as_str().unwrap_or("")));
        return Ok(files
            .iter()
            .map(|f| {
                (
                    PackRelease {
                        url: f["downloadUrl"].as_str().unwrap_or("").to_string(),
                        filename: f["fileName"].as_str().unwrap_or("modpack.zip").to_string(),
                        version: f["displayName"].as_str().unwrap_or("").to_string(),
                        id: f["id"].as_u64().map(|i| i.to_string()).unwrap_or_default(),
                    },
                    f["releaseType"] == 1,
                    f["gameVersions"]
                        .as_array()
                        .map(|g| g.iter().filter_map(Value::as_str).filter(|v| v.starts_with(|c: char| c.is_ascii_digit())).map(str::to_string).collect())
                        .unwrap_or_default(),
                )
            })
            .collect());
    }
    let url = format!("{}/project/{project_id}/version", crate::modrinth::API_BASE);
    let versions: Vec<Value> = agent.get(&url).call().with_context(|| format!("Modrinth: {url}"))?.into_json()?;
    Ok(versions
        .iter()
        .filter_map(|v| {
            let files = v["files"].as_array()?;
            let primary = files.iter().find(|f| f["primary"] == true).or_else(|| files.first())?;
            Some((
                PackRelease {
                    url: primary["url"].as_str()?.to_string(),
                    filename: primary["filename"].as_str().unwrap_or("modpack.mrpack").to_string(),
                    version: v["version_number"].as_str().unwrap_or("").to_string(),
                    id: v["id"].as_str().unwrap_or("").to_string(),
                },
                v["version_type"] == "release",
                v["game_versions"].as_array().map(|g| g.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            ))
        })
        .collect())
}

/// Последний выпуск сборки: первый релиз, иначе самый новый. `game_version` — сначала ищем выпуск для этой
/// версии игры (в каталоге стоит «Только для моей версии игры»), нет такого — берём последний.
pub fn latest_release(agent: &ureq::Agent, project_id: &str, game_version: Option<&str>) -> Result<PackRelease> {
    pick_release(&releases(agent, project_id)?, game_version).context(tr!("у сборки нет файлов для скачивания"))
}

fn pick_release(all: &[(PackRelease, bool, Vec<String>)], game_version: Option<&str>) -> Option<PackRelease> {
    let newest = |list: Vec<&(PackRelease, bool, Vec<String>)>| {
        list.iter().find(|(_, release, _)| *release).or_else(|| list.first()).map(|(r, _, _)| r.clone())
    };
    if let Some(game) = game_version {
        let matching = all.iter().filter(|(_, _, games)| games.iter().any(|g| g == game)).collect();
        if let Some(found) = newest(matching) {
            return Some(found);
        }
    }
    newest(all.iter().collect())
}

/// Поставлен ли этот выпуск: точнее всего по id файла, у старых установок — по номеру версии
/// (в названии файла целиком: 1.24.1 ≠ 1.24.10).
pub fn same_version(state: &Value, release: &PackRelease) -> bool {
    if let Some(id) = state["file_id"].as_str().filter(|s| !s.is_empty()) {
        if !release.id.is_empty() {
            return id == release.id;
        }
    }
    let version = state["version"].as_str().unwrap_or("");
    if version.is_empty() {
        return false;
    }
    version == release.version || contains_version(&release.version, version) || contains_version(&release.filename, version)
}

fn contains_version(text: &str, version: &str) -> bool {
    text.match_indices(version).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after: Vec<char> = text[i + version.len()..].chars().take(2).collect();
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let bad_before = before.is_some_and(|c| word(c) || c == '.');
        let bad_after = after.first().is_some_and(|&c| word(c)) || (after.first() == Some(&'.') && after.get(1).is_some_and(|c| c.is_ascii_digit()));
        !bad_before && !bad_after
    })
}

/// Выпуск, который поставлен (по запомненному id файла или версии).
pub fn installed_release(agent: &ureq::Agent, state: &Value) -> Result<PackRelease> {
    let project = state["project_id"].as_str().unwrap_or("");
    releases(agent, project)?
        .into_iter()
        .map(|(r, _, _)| r)
        .find(|r| same_version(state, r))
        .context(tr!("поставленного выпуска сборки больше нет в каталоге"))
}

/// Скачивает файл сборки в `folder` (повторно не качает, если он уже там).
pub fn download_pack(agent: &ureq::Agent, release: &PackRelease, folder: &Path, cancelled: &AtomicBool) -> Result<PathBuf> {
    if release.url.is_empty() {
        bail!(tr!("Автор разрешает скачивать эту сборку только с сайта CurseForge"));
    }
    fs::create_dir_all(folder)?;
    let path = folder.join(safe_name(&release.filename));
    let file = PackFile { path: String::new(), url: Some(release.url.clone()), name: release.filename.clone(), ..Default::default() };
    fetch(agent, &file, &path, cancelled, &|_| {}, None)?;
    Ok(path)
}

// --- Куда ставить ---

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    pub game_dir: PathBuf,
    /// Prism / MultiMC: папка экземпляра (в ней mmc-pack.json и instance.cfg)
    pub instance_dir: Option<PathBuf>,
    /// manual / prism / multimc — как `source` сборки в настройках
    pub source: String,
    pub name: String,
    /// Папку создали для сборки: при неудаче её можно удалить целиком
    pub fresh: bool,
    /// Minecraft Launcher: его .minecraft (versions, launcher_profiles.json)
    pub minecraft_dir: Option<PathBuf>,
    /// Заполняется после установки: id новой установки Minecraft Launcher
    pub launcher_id: String,
    /// Папка: поставить загрузчик в её versions (Legacy Launcher и т.п.)
    pub loader_here: bool,
    /// Заполняется при установке: id версии загрузчика в versions
    pub version_id: String,
    /// Modrinth App: его папка данных — записать профиль в app.db
    pub modrinth_root: Option<PathBuf>,
    /// CurseForge App: собрать архив для импорта (сюда), а не ставить
    pub curseforge_zip: Option<PathBuf>,
}

impl Target {
    /// Что удалить при отмене: новая папка экземпляра или игры (в папке пользователя ничего не трогаем).
    pub fn cleanup_dir(&self) -> Option<&Path> {
        self.fresh.then(|| self.instance_dir.as_deref().unwrap_or(&self.game_dir))
    }
}

pub fn launcher_title(kind: &str) -> &'static str {
    crate::transfer::launcher_title(kind)
}

/// Папка экземпляров лаунчера: может быть задана в prismlauncher.cfg / multimc.cfg (InstanceDir=).
pub fn instances_root(launcher_root: &Path) -> PathBuf {
    for cfg in ["prismlauncher.cfg", "multimc.cfg"] {
        if let Ok(text) = fs::read_to_string(launcher_root.join(cfg)) {
            if let Some(value) = text.lines().find_map(|l| l.strip_prefix("InstanceDir=")) {
                let value = PathBuf::from(value.trim());
                return if value.is_absolute() { value } else { launcher_root.join(value) };
            }
        }
    }
    launcher_root.join("instances")
}

/// Лаунчеры на компьютере, куда можно поставить сборку: (ключ, папка).
pub fn launchers() -> Vec<(String, PathBuf)> {
    crate::transfer::available_launchers()
}

pub fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let base = safe_name(name);
    let mut path = parent.join(&base);
    let mut n = 2;
    while path.exists() {
        path = parent.join(format!("{base} ({n})"));
        n += 1;
    }
    path
}

pub fn prism_target(instances: &Path, name: &str, source: &str) -> Target {
    let instance = unique_dir(instances, name);
    Target {
        game_dir: instance.join("minecraft"),
        instance_dir: Some(instance),
        source: source.into(),
        name: name.into(),
        fresh: true,
        ..Default::default()
    }
}

/// `own_folder` — создать внутри `parent` папку с названием сборки; иначе ставить прямо в `parent`.
/// `loader_here` — поставить загрузчик в папку versions этой папки игры.
pub fn folder_target(parent: &Path, name: &str, own_folder: bool, loader_here: bool) -> Target {
    let (game_dir, fresh) = if own_folder { (unique_dir(parent, name), true) } else { (parent.to_path_buf(), folder_is_empty(parent)) };
    Target { game_dir, source: "manual".into(), name: name.into(), fresh, loader_here, ..Default::default() }
}

pub fn folder_is_empty(path: &Path) -> bool {
    fs::read_dir(path).map(|mut d| d.next().is_none()).unwrap_or(true)
}

pub fn folder_has_mods(path: &Path) -> bool {
    fs::read_dir(path.join("mods"))
        .map(|d| d.flatten().any(|e| crate::jar::is_mod_file(&e.file_name().to_string_lossy())))
        .unwrap_or(false)
}

// --- Сборка Prism / MultiMC ---

/// Настройки новой сборки Prism — те же поля, что Prism пишет сам.
const PRISM_CFG_DEFAULTS: &[(&str, &str)] = &[
    ("AutomaticJava", "true"), ("ExportAuthor", ""), ("ExportName", ""), ("ExportOptionalFiles", "true"),
    ("ExportSummary", ""), ("ExportVersion", "1.0.0"), ("GlobalDataPacksEnabled", "false"), ("GlobalDataPacksPath", ""),
    ("IgnoreJavaCompatibility", "false"), ("JoinServerOnLaunch", "false"), ("LogPrePostOutput", "true"),
    ("ManagedPack", "false"), ("ManagedPackID", ""), ("ManagedPackName", ""), ("ManagedPackType", ""),
    ("ManagedPackURL", ""), ("ManagedPackVersionID", ""), ("ManagedPackVersionName", ""), ("ModDownloadLoaders", "[]"),
    ("OverrideCommands", "false"), ("OverrideConsole", "false"), ("OverrideEnv", "false"),
    ("OverrideGameTime", "false"), ("OverrideJavaArgs", "false"), ("OverrideJavaLocation", "false"),
    ("OverrideLegacySettings", "false"), ("OverrideMemory", "false"), ("OverrideMiscellaneous", "false"),
    ("OverrideModDownloadLoaders", "false"), ("OverrideNativeWorkarounds", "false"), ("OverridePerformance", "false"),
    ("OverrideWindow", "false"), ("Profiler", ""), ("UseAccountForInstance", "false"), ("lastLaunchTime", "0"),
    ("lastTimePlayed", "0"), ("linkedInstances", "[]"), ("notes", ""), ("shortcuts", ""), ("totalTimePlayed", "0"),
];

pub(crate) fn random_hex() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i ^ std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0));
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

pub fn prism_instance_cfg(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = if name.is_empty() { "Modpack".to_string() } else { name };
    let mut lines = vec![
        "[General]".to_string(),
        "ConfigVersion=1.3".into(),
        "InstanceType=OneSix".into(),
        "iconKey=default".into(),
        format!("name={name}"),
    ];
    lines.extend(PRISM_CFG_DEFAULTS.iter().map(|(k, v)| format!("{k}={v}")));
    lines.push(format!("uuid={}", random_hex()));
    lines.join("\n") + "\n"
}

/// instance.cfg сборки Prism / MultiMC по папке игры (None — это не их сборка).
pub fn prism_cfg_path(game_dir: &Path) -> Option<PathBuf> {
    let folder = game_dir.parent()?;
    (folder.join("mmc-pack.json").is_file() && folder.join("instance.cfg").is_file()).then(|| folder.join("instance.cfg"))
}

fn cfg_keys(text: &str) -> Vec<String> {
    text.lines().filter(|l| l.contains('=') && !l.starts_with(';')).map(|l| l.split('=').next().unwrap_or("").trim().to_string()).collect()
}

/// Каких полей не хватает в instance.cfg (сборки, поставленные старыми версиями программы).
pub fn missing_prism_cfg(game_dir: &Path) -> Vec<String> {
    let Some(text) = prism_cfg_path(game_dir).and_then(|p| fs::read(p).ok()) else { return Vec::new() };
    let have = cfg_keys(&String::from_utf8_lossy(&text));
    PRISM_CFG_DEFAULTS
        .iter()
        .map(|(k, _)| *k)
        .chain(["uuid"])
        .filter(|k| !have.iter().any(|h| h == k))
        .map(str::to_string)
        .collect()
}

/// Дописывает в секцию [General] instance.cfg недостающие поля со значениями по умолчанию (заданные не меняются).
/// Перед записью — копия `instance.cfg.modupdater.bak`. Возвращает, сколько полей добавлено.
pub fn complete_prism_cfg(game_dir: &Path) -> Result<usize> {
    let Some(path) = prism_cfg_path(game_dir) else { return Ok(0) };
    let missing = missing_prism_cfg(game_dir);
    if missing.is_empty() {
        return Ok(0);
    }
    let text = String::from_utf8_lossy(&fs::read(&path)?).into_owned();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let added: Vec<String> = missing
        .iter()
        .map(|key| {
            let value = if key == "uuid" { random_hex() } else { PRISM_CFG_DEFAULTS.iter().find(|(k, _)| k == key).map(|(_, v)| v.to_string()).unwrap_or_default() };
            format!("{key}={value}")
        })
        .collect();
    match lines.iter().position(|l| l.trim().eq_ignore_ascii_case("[general]")) {
        None => lines.splice(0..0, std::iter::once("[General]".to_string()).chain(added.iter().cloned())).for_each(drop),
        Some(general) => {
            let mut end = (general + 1..lines.len()).find(|&i| lines[i].starts_with('[')).unwrap_or(lines.len());
            while end > general + 1 && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            lines.splice(end..end, added.iter().cloned()).for_each(drop);
        }
    }
    fs::copy(&path, PathBuf::from(format!("{}.modupdater.bak", path.display())))?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, lines.join("\n") + "\n")?;
    fs::rename(&tmp, &path)?;
    Ok(added.len())
}

pub fn loader_uid(loader: &str) -> Option<&'static str> {
    match loader {
        "fabric" => Some("net.fabricmc.fabric-loader"),
        "quilt" => Some("org.quiltmc.quilt-loader"),
        "forge" => Some("net.minecraftforge"),
        "neoforge" => Some("net.neoforged"),
        _ => None,
    }
}

/// «1.20.1-47.2.0» → «47.2.0»: так версия Forge записана в справочнике Prism.
pub fn forge_version(game_version: &str, loader_version: &str) -> String {
    loader_version.strip_prefix(&format!("{game_version}-")).unwrap_or(loader_version).to_string()
}

fn prism_meta(agent: &ureq::Agent, uid: &str, version: &str) -> Result<Value> {
    let url = format!("{PRISM_META}/{uid}/{version}.json");
    let data: Value = agent.get(&url).call().with_context(|| tr!("справочник Prism: {0} {1}", uid, version))?.into_json()?;
    if !data.is_object() {
        bail!(tr!("справочник Prism вернул непонятный ответ для {0} {1}", uid, version));
    }
    Ok(data)
}

/// Компонент mmc-pack.json со сведениями из справочника Prism (как лаунчер хранит сам: cached*).
fn prism_component(agent: &ureq::Agent, uid: &str, version: &str, flags: &[(&str, Value)]) -> Value {
    let mut component = json!({"uid": uid, "version": version});
    for (k, v) in flags {
        component[*k] = v.clone();
    }
    if let Ok(meta) = prism_meta(agent, uid, version) {
        component["cachedName"] = meta.get("name").cloned().unwrap_or_else(|| uid.into());
        component["cachedVersion"] = version.into();
        if let Some(requires) = meta.get("requires").filter(|r| r.as_array().is_some_and(|a| !a.is_empty())) {
            component["cachedRequires"] = requires.clone();
        }
        if meta["volatile"] == true {
            component["cachedVolatile"] = true.into();
        }
    }
    component
}

/// Компоненты mmc-pack.json под версию игры и загрузчик сборки (из справочника Prism).
pub fn prism_components(agent: &ureq::Agent, plan: &PackPlan) -> Result<Vec<Value>> {
    let game = plan.game_version.clone().context(tr!("в сборке не указана версия Minecraft"))?;
    let meta = prism_meta(agent, MINECRAFT_UID, &game).with_context(|| tr!("нет Minecraft {0} в справочнике Prism", game))?;
    let requires = meta.get("requires").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut components = Vec::new();
    for need in &requires {
        if let (Some(uid), Some(version)) = (need["uid"].as_str(), need["equals"].as_str().or(need["suggests"].as_str())) {
            components.push(prism_component(agent, uid, version, &[("dependencyOnly", true.into())]));
        }
    }
    let mut minecraft = prism_component(agent, MINECRAFT_UID, &game, &[("important", true.into())]);
    if minecraft.get("cachedRequires").is_none() {
        minecraft["cachedRequires"] = Value::Array(requires);
    }
    components.push(minecraft);
    let loader = plan.loader.as_deref().unwrap_or("");
    if matches!(loader, "fabric" | "quilt") {
        components.push(prism_component(agent, INTERMEDIARY_UID, &game, &[("dependencyOnly", true.into())]));
    }
    if let (Some(uid), Some(version)) = (loader_uid(loader), plan.loader_version.as_deref()) {
        let version = if loader == "forge" { forge_version(&game, version) } else { version.to_string() };
        components.push(prism_component(agent, uid, &version, &[]));
    }
    Ok(components)
}

/// Новая сборка Prism / MultiMC: собирается во временной папке рядом с instances и появляется в них
/// одним переименованием — иначе Prism увидит пустую папку и покажет сборку только после перезапуска.
pub fn write_prism_instance(agent: &ureq::Agent, target: &mut Target, plan: &PackPlan) -> Result<()> {
    let components = prism_components(agent, plan)?;
    let instance = target.instance_dir.clone().context(tr!("нет папки экземпляра"))?;
    let root = instance.parent().context(tr!("нет папки экземпляров"))?.to_path_buf();
    fs::create_dir_all(&root)?;
    let game_name = target.game_dir.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| "minecraft".into());
    // Временная папка — рядом с instances (Prism считает сборкой любую папку внутри instances)
    let staging_parent = root.parent().filter(|p| fs::metadata(p).map(|m| !m.permissions().readonly()).unwrap_or(false)).unwrap_or(&root);
    let staging = staging_parent.join(format!(".modupdater-new-{}", &random_hex()[..12]));
    let result = (|| -> Result<()> {
        fs::create_dir_all(staging.join(&game_name))?;
        fs::write(staging.join("instance.cfg"), prism_instance_cfg(if target.name.is_empty() { &plan.name } else { &target.name }))?;
        let pack = json!({"components": components, "formatVersion": 1});
        fs::write(staging.join("mmc-pack.json"), serde_json::to_string_pretty(&pack)?)?;
        let mut instance = instance.clone();
        if instance.exists() {
            instance = unique_dir(&root, &instance.file_name().unwrap_or_default().to_string_lossy());
        }
        if fs::rename(&staging, &instance).is_err() {
            copy_dir(&staging, &instance)?; // Другой диск — копируем
            let _ = fs::remove_dir_all(&staging);
        }
        target.game_dir = instance.join(&game_name);
        target.instance_dir = Some(instance);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

// --- Скачивание ---

struct Meter {
    total_files: usize,
    total_bytes: u64,
    files: usize,
    bytes: u64,
    current: String,
    samples: VecDeque<(Instant, u64)>,
    reported: Instant,
}

impl Meter {
    fn text(&self) -> String {
        let (start, first) = self.samples.front().copied().unwrap_or((Instant::now(), 0));
        let (end, last) = self.samples.back().copied().unwrap_or((Instant::now(), 0));
        let secs = end.duration_since(start).as_secs_f64();
        let speed = if secs > 0.0 { ((last - first) as f64 / secs) as u64 } else { 0 };
        let total = if self.total_bytes > 0 { format_size(self.total_bytes.max(self.bytes)) } else { "?".into() };
        tr!("{0} · {1} из {2} · {3}/с", self.current, format_size(self.bytes), total, format_size(speed))
    }
}

fn add(meter: &Mutex<Meter>, progress: Progress, bytes: u64, name: &str, file_done: bool) {
    let report = {
        let mut m = meter.lock().unwrap();
        m.bytes += bytes;
        if file_done {
            m.files += 1;
        }
        if !name.is_empty() {
            m.current = name.to_string();
        }
        let now = Instant::now();
        let total = m.bytes;
        m.samples.push_back((now, total));
        while m.samples.len() > 2 && now.duration_since(m.samples[0].0) > Duration::from_secs(3) {
            m.samples.pop_front();
        }
        if !file_done && now.duration_since(m.reported) < Duration::from_millis(250) {
            None
        } else {
            m.reported = now;
            Some((m.files, m.total_files, m.text()))
        }
    };
    if let Some((done, total, text)) = report {
        progress(done, total, &text);
    }
}

/// Один файл: докачка с места обрыва (Range) до трёх раз, проверка хеша. `on_bytes(сколько добавилось)`.
/// `track` — загрузка на странице «Загрузки» и ключ файла: там видны байты, а пауза останавливает поток.
fn fetch(
    agent: &ureq::Agent,
    file: &PackFile,
    dest: &Path,
    cancelled: &AtomicBool,
    on_bytes: &dyn Fn(u64),
    track: Option<(&crate::downloads::Job, &str)>,
) -> Result<()> {
    let url = file.url.as_deref().context(tr!("файл только с сайта"))?;
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    if let Some((job, key)) = track {
        job.file_started(key);
    }
    let mut written = 0u64;
    let mut attempts = 0;
    let mut resumed = false;
    let result = loop {
        if cancelled.load(Ordering::Relaxed) {
            break Err(anyhow::anyhow!(tr!("отменено")));
        }
        let request = if written > 0 { agent.get(url).set("Range", &format!("bytes={written}-")) } else { agent.get(url) };
        let attempt = (|| -> std::result::Result<(), (bool, anyhow::Error)> {
            let response = request.call().map_err(|e| (matches!(e, ureq::Error::Transport(_)), anyhow::anyhow!("{e}")))?;
            if written > 0 && response.status() != 206 {
                written = 0; // Сервер не умеет докачку — файл целиком
                if let Some((job, key)) = track {
                    job.file_reset(key);
                }
            }
            let mut out = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(written > 0)
                .truncate(written == 0)
                .open(dest)
                .map_err(|e| (false, e.into()))?;
            let mut reader = response.into_reader();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                if cancelled.load(Ordering::Relaxed) {
                    return Err((false, anyhow::anyhow!(tr!("отменено"))));
                }
                if track.is_some_and(|(job, _)| job.wait_if_paused()) {
                    resumed = true; // После паузы — новое соединение с того же места
                    return Err((true, anyhow::anyhow!(tr!("на паузе"))));
                }
                let n = reader.read(&mut buf).map_err(|e| (true, e.into()))?;
                if n == 0 {
                    return Ok(());
                }
                out.write_all(&buf[..n]).map_err(|e| (false, e.into()))?;
                written += n as u64;
                on_bytes(n as u64);
                if let Some((job, key)) = track {
                    job.file_bytes(key, n as u64);
                }
            }
        })();
        match attempt {
            Ok(()) => break Ok(()),
            Err(_) if std::mem::take(&mut resumed) => {}
            Err((true, _)) if attempts < RETRIES => {
                attempts += 1;
                std::thread::sleep(Duration::from_secs(2u64.pow(attempts).min(8)));
            }
            Err((_, e)) => break Err(e),
        }
    };
    if let Err(e) = result {
        let _ = fs::remove_file(dest);
        return Err(e);
    }
    if !file.hashes.is_empty() && !hash::verify(dest, &file.hashes)? {
        let _ = fs::remove_file(dest);
        bail!(tr!("контрольная сумма не совпала"));
    }
    Ok(())
}

/// Ошибки отдельных файлов: (путь в сборке, причина).
pub type FileErrors = Vec<(String, String)>;

/// Качает файлы сборки `paths` в папку игры по несколько сразу. Возвращает не скачавшиеся файлы.
/// Отмена — Err.
pub fn download_files(
    agent: &ureq::Agent,
    plan: &PackPlan,
    game_dir: &Path,
    paths: &[String],
    progress: Progress,
    cancelled: &AtomicBool,
) -> Result<FileErrors> {
    let jobs: Vec<(&PackFile, PathBuf)> = plan
        .files
        .iter()
        .filter(|f| f.url.is_some() && paths.contains(&f.path))
        .filter_map(|f| safe_relative(&f.path).map(|r| (f, game_dir.join(r))))
        .collect();
    download_to(agent, &jobs, progress, cancelled)
}

/// Качает файлы в указанные места (сначала в `<место>.part`, затем переименование) по несколько сразу.
pub(crate) fn download_to(agent: &ureq::Agent, jobs: &[(&PackFile, PathBuf)], progress: Progress, cancelled: &AtomicBool) -> Result<FileErrors> {
    let meter = Mutex::new(Meter {
        total_files: jobs.len(),
        total_bytes: jobs.iter().map(|(f, _)| f.size).sum(),
        files: 0,
        bytes: 0,
        current: String::new(),
        samples: VecDeque::from([(Instant::now(), 0)]),
        reported: Instant::now(),
    });
    progress(0, jobs.len(), tr!("Начинаем загрузку…"));
    let queue = Mutex::new(jobs.iter().collect::<VecDeque<_>>());
    let job = crate::downloads::current();
    let key = |f: &PackFile| if f.path.is_empty() { f.name.clone() } else { f.path.clone() };
    if let Some(job) = &job {
        for (file, _) in jobs {
            job.add_file(&key(file), &file.name, file.size);
        }
    }
    let errors = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..PARALLEL {
            s.spawn(|| loop {
                let Some((file, dest)) = queue.lock().unwrap().pop_front() else { break };
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let part = PathBuf::from(format!("{}.part", dest.display()));
                let file_key = key(file);
                let track = job.as_deref().map(|j| (j, file_key.as_str()));
                let result = fetch(agent, file, &part, cancelled, &|n| add(&meter, progress, n, &file.name, false), track)
                    .and_then(|()| fs::rename(&part, dest).map_err(Into::into));
                if let Some((job, key)) = track {
                    match &result {
                        Ok(()) => job.file_done(key, None, false),
                        Err(_) if cancelled.load(Ordering::Relaxed) => job.file_done(key, None, true),
                        Err(e) => job.file_done(key, Some(&format!("{e:#}")), false),
                    }
                }
                match result {
                    Ok(()) => add(&meter, progress, 0, &file.name, true),
                    Err(e) if !cancelled.load(Ordering::Relaxed) => errors.lock().unwrap().push((file.path.clone(), format!("{e:#}"))),
                    Err(_) => {}
                }
            });
        }
    });
    if cancelled.load(Ordering::Relaxed) {
        bail!(tr!("отменено"));
    }
    Ok(errors.into_inner().unwrap())
}

/// Настройки модов, ресурспаки и прочее из overrides архива — в папку игры.
pub fn extract_overrides(plan: &PackPlan, game_dir: &Path) -> Result<()> {
    if plan.archive.as_os_str().is_empty() {
        return Ok(());
    }
    let mut zip = zip::ZipArchive::new(File::open(&plan.archive)?)?;
    for prefix in &plan.overrides {
        for i in 0..zip.len() {
            let mut member = zip.by_index(i)?;
            if member.is_dir() {
                continue;
            }
            let Some(relative) = member.name().strip_prefix(prefix.as_str()).and_then(safe_relative) else { continue };
            let dest = game_dir.join(relative);
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir)?;
            }
            let mut out = File::create(&dest)?;
            std::io::copy(&mut member, &mut out)?;
        }
    }
    Ok(())
}

/// Ставит сборку: экземпляр лаунчера, файлы, настройки сборки, запомненный состав.
/// Возвращает ошибки отдельных файлов (пустой список — всё скачано). Отмена или общая ошибка — Err.
pub fn install(
    agent: &ureq::Agent,
    plan: &PackPlan,
    target: &mut Target,
    project_id: &str,
    title: &str,
    progress: Progress,
    cancelled: &AtomicBool,
) -> Result<FileErrors> {
    progress(0, plan.files.len(), tr!("Готовим сборку…"));
    if let (Some(zip), "curseforge") = (&target.curseforge_zip, plan.kind.as_str()) {
        // Сборка и так в формате CurseForge: приложение само скачает моды при импорте
        if let Some(dir) = zip.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::copy(&plan.archive, zip)?;
        return Ok(Vec::new());
    }
    let total = plan.files.len();
    crate::transfer::prepare_target(agent, target, plan, &|text| progress(0, total, text))?;
    let paths: Vec<String> = plan.files.iter().filter(|f| f.url.is_some()).map(|f| f.path.clone()).collect();
    let errors = download_files(agent, plan, &target.game_dir, &paths, progress, cancelled)?;
    progress(paths.len(), paths.len(), tr!("Распаковываем настройки сборки…"));
    extract_overrides(plan, &target.game_dir)?;
    unpack_worlds(plan, &target.game_dir);
    spread_datapacks(plan, &target.game_dir);
    if target.curseforge_zip.is_some() {
        // Архив для импорта в CurseForge App: всё скачанное — в overrides
        progress(paths.len(), paths.len(), tr!("Упаковываем архив для CurseForge App…"));
        crate::transfer::pack_for_curseforge(target, plan)?;
        return Ok(errors);
    }
    save_state(plan, project_id, &target.game_dir, title)?;
    crate::transfer::register_target(target, plan)?;
    Ok(errors)
}

// --- Запомненный состав сборки (как Python modpack_install.save_state) ---

pub fn state_path(game_dir: &Path) -> PathBuf {
    game_dir.join(STATE_DIR).join(STATE_FILE)
}

/// Файлы overrides архива: путь в папке игры → запись архива (client-overrides важнее overrides).
pub fn override_map(plan: &PackPlan) -> BTreeMap<String, String> {
    let Ok(mut zip) = File::open(&plan.archive).map_err(anyhow::Error::from).and_then(|f| Ok(zip::ZipArchive::new(f)?)) else {
        return BTreeMap::new();
    };
    let names: Vec<String> = (0..zip.len()).filter_map(|i| zip.by_index(i).ok().filter(|m| !m.is_dir()).map(|m| m.name().to_string())).collect();
    let mut out = BTreeMap::new();
    for prefix in &plan.overrides {
        for name in &names {
            if let Some(relative) = name.strip_prefix(prefix.as_str()) {
                if safe_relative(relative).is_some() {
                    out.insert(relative.to_string(), name.clone());
                }
            }
        }
    }
    out
}

fn override_members(plan: &PackPlan) -> Vec<String> {
    override_map(plan).into_keys().collect()
}

pub fn save_state(plan: &PackPlan, project_id: &str, game_dir: &Path, title: &str) -> Result<()> {
    let previous = load_state(game_dir);
    let mut overrides = serde_json::Map::new();
    for relative in override_members(plan) {
        let path = game_dir.join(&relative);
        if path.is_file() {
            overrides.insert(relative, hash::sha1(&path)?.into());
        }
    }
    let file_id = plan.source.as_ref().map(|s| Value::from(s.id.clone())).unwrap_or_else(|| {
        previous
            .as_ref()
            .filter(|p| p["version"] == plan.version.as_str())
            .map(|p| p["file_id"].clone())
            .unwrap_or(Value::Null)
    });
    let state = json!({
        "project_id": project_id,
        "title": if title.is_empty() { plan.name.as_str() } else { title },
        "version": plan.version,
        "game_version": plan.game_version,
        "loader": plan.loader,
        "loader_version": plan.loader_version,
        "files": plan.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "overrides": overrides,
        "archive": fs::canonicalize(&plan.archive).map(|p| p.display().to_string().trim_start_matches(r"\\?\").to_string()).unwrap_or_default(),
        "file_id": file_id,
    });
    let path = state_path(game_dir);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

/// Сборка из каталога, поставленная программой (любой из версий), или None.
pub fn load_state(game_dir: &Path) -> Option<Value> {
    let text = fs::read_to_string(state_path(game_dir)).ok()?;
    let state: Value = serde_json::from_str(&text).ok()?;
    state["project_id"].as_str().filter(|s| !s.is_empty())?;
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;


    fn make_mrpack(dir: &Path) -> PathBuf {
        let path = dir.join("pack.mrpack");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("modrinth.index.json", opts).unwrap();
        zip.write_all(
            br#"{"formatVersion":1,"game":"minecraft","versionId":"1.2.0","name":"Test Pack",
                "files":[
                  {"path":"mods/a.jar","hashes":{"sha1":"x"},"downloads":["https://cdn/a.jar"],"fileSize":10},
                  {"path":"mods/server.jar","env":{"client":"unsupported","server":"required"},"downloads":["https://cdn/s.jar"]},
                  {"path":"../evil.jar","downloads":["https://cdn/e.jar"]}
                ],
                "dependencies":{"minecraft":"1.21.1","fabric-loader":"0.16.5"}}"#,
        )
        .unwrap();
        zip.start_file("overrides/config/a.toml", opts).unwrap();
        zip.write_all(b"a=1").unwrap();
        zip.start_file("client-overrides/options.txt", opts).unwrap();
        zip.write_all(b"fov:90").unwrap();
        zip.start_file("overrides/../../escape.txt", opts).unwrap();
        zip.write_all(b"no").unwrap();
        zip.finish().unwrap();
        path
    }

    #[test]
    fn reads_mrpack_and_extracts_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let plan = load_mrpack(&make_mrpack(dir.path())).unwrap();
        assert_eq!(plan.name, "Test Pack");
        assert_eq!(plan.version, "1.2.0");
        assert_eq!(plan.game_version.as_deref(), Some("1.21.1"));
        assert_eq!(plan.loader.as_deref(), Some("fabric"));
        assert_eq!(plan.loader_version.as_deref(), Some("0.16.5"));
        assert_eq!(plan.files.len(), 1, "серверный файл и путь наружу пропущены");
        assert_eq!(plan.files[0].name, "a.jar");

        let game = dir.path().join("game");
        extract_overrides(&plan, &game).unwrap();
        assert_eq!(fs::read_to_string(game.join("config/a.toml")).unwrap(), "a=1");
        assert_eq!(fs::read_to_string(game.join("options.txt")).unwrap(), "fov:90");
        assert!(!dir.path().join("escape.txt").exists());

        save_state(&plan, "proj123", &game, "").unwrap();
        let state = load_state(&game).unwrap();
        assert_eq!(state["project_id"], "proj123");
        assert_eq!(state["title"], "Test Pack");
        assert_eq!(state["files"][0], "mods/a.jar");
        assert!(state["overrides"]["config/a.toml"].is_string());
    }

    #[test]
    fn picks_release_for_game_version() {
        let r = |v: &str, release: bool, games: &[&str]| {
            (PackRelease { version: v.into(), ..Default::default() }, release, games.iter().map(|g| g.to_string()).collect())
        };
        let all = vec![r("15-beta", false, &["26.2"]), r("14.1", true, &["26.2"]), r("9.0", true, &["1.21.1"]), r("8.9", true, &["1.21.1"])];
        assert_eq!(pick_release(&all, None).unwrap().version, "14.1");
        assert_eq!(pick_release(&all, Some("1.21.1")).unwrap().version, "9.0");
        assert_eq!(pick_release(&all, Some("1.7.10")).unwrap().version, "14.1");
    }

    #[test]
    fn names_and_targets() {
        assert_eq!(safe_name(r#"My: Pack?"#), "My_ Pack_");
        assert_eq!(safe_name(" . "), "Modpack");
        assert_eq!(forge_version("1.20.1", "1.20.1-47.2.0"), "47.2.0");
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Pack")).unwrap();
        assert_eq!(unique_dir(dir.path(), "Pack"), dir.path().join("Pack (2)"));
        let t = prism_target(dir.path(), "Pack", "prism");
        assert_eq!(t.game_dir, dir.path().join("Pack (2)").join("minecraft"));
        let cfg = prism_instance_cfg("My\nPack");
        assert!(cfg.contains("name=My Pack") && cfg.contains("InstanceType=OneSix") && cfg.contains("uuid="));
        fs::write(dir.path().join("prismlauncher.cfg"), "InstanceDir=inst\n").unwrap();
        assert_eq!(instances_root(dir.path()), dir.path().join("inst"));
    }
}
