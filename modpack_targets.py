"""
Куда ставить готовую сборку (без Qt): лаунчеры на компьютере, цели установки, сборки Prism / MultiMC, перенос
сборки в другой лаунчер.

    available_launchers()                        — какие лаунчеры есть (Prism, MultiMC, Minecraft Launcher, Modrinth App…)
    make_target(kind, root, name) / folder_target(…)  — новая сборка в лаунчере или папка
    prepare_target(…) → файлы сборки → register_target(…)  — загрузчик и экземпляр лаунчера до файлов, запись после
    transfer(…)                                  — перенос сборки в другой лаунчер

Выделено из modpack_install: там остались чтение сборки, скачивание и установка.
"""
import json
import logging
import os
from dataclasses import dataclass
from typing import Dict, List, Optional

import modpack_install
from i18n import tr
from modpack_install import (
    PackPlan, safe_name, versions_plan,
)


# --- Куда ставить ---

@dataclass
class Target:
    game_dir: str
    instance_dir: Optional[str] = None  # Для Prism: папка экземпляра (в ней mmc-pack.json и instance.cfg)
    source: str = "manual"
    minecraft_dir: Optional[str] = None  # Для Minecraft Launcher: его .minecraft (versions, launcher_profiles.json)
    name: str = ""                       # Название установки в Minecraft Launcher
    launcher_id: str = ""                # Заполняется после установки: id новой установки лаунчера
    fresh: bool = True                   # Папку создали для сборки: при отмене её можно удалить целиком
    loader_here: bool = False            # Папка: поставить загрузчик в её versions (Legacy Launcher и т.п.)
    version_id: str = ""                 # Заполняется после установки: id версии загрузчика в versions
    modrinth_root: str = ""              # Modrinth App: его папка данных — записать профиль в app.db
    curseforge_zip: str = ""             # CurseForge App: собрать архив для импорта (сюда), а не ставить


# Куда можно поставить сборку: ключ → название. Какие из них есть на компьютере — available_launchers()
LAUNCHER_TITLES = {"prism": "Prism Launcher", "multimc": "MultiMC", "official": "Minecraft Launcher",
                   "modrinth": "Modrinth App", "curseforge": "CurseForge App"}


def available_launchers() -> Dict[str, str]:
    """Лаунчеры на этом компьютере: ключ → папка (экземпляров Prism/MultiMC, .minecraft, данных Modrinth App…)."""
    import modrinth_app
    import official_launcher
    from launchers import _appdata, _prism_instance_dir
    appdata = _appdata()
    result = {}
    for key, folder in (("prism", "PrismLauncher"), ("multimc", "MultiMC")):
        root = os.path.join(appdata, folder)
        if os.path.isdir(root):
            result[key] = _prism_instance_dir(root)
    minecraft = official_launcher.minecraft_dir()
    if os.path.isdir(minecraft):
        result["official"] = minecraft
    modrinth = modrinth_app.find_root()
    if modrinth:
        result["modrinth"] = modrinth
    curseforge = os.path.join(os.path.expanduser("~"), "curseforge", "minecraft")
    if os.path.isdir(curseforge):
        result["curseforge"] = curseforge
    return result


def make_target(kind: str, root: str, name: str) -> Target:
    """Новая сборка в лаунчере kind (ключ LAUNCHER_TITLES); root — его папка из available_launchers()."""
    if kind in ("prism", "multimc"):
        return prism_target(root, name, kind)
    if kind == "official":
        return official_target(root, name)
    if kind == "modrinth":
        return Target(game_dir=unique_dir(os.path.join(root, "profiles"), name), source="modrinth",
                      modrinth_root=root, name=name)
    if kind == "curseforge":  # Ставим во временную папку и упаковываем в архив для импорта
        import config as app_config
        return Target(game_dir=unique_dir(os.path.join(app_config.CONFIG_DIR, "staging"), name), source="curseforge",
                      name=name, curseforge_zip=os.path.join(modpack_install.downloads_folder(), f"{safe_name(name)} (CurseForge).zip"))
    raise ValueError(tr("Неизвестный лаунчер: {0}", kind))


def unique_dir(parent: str, name: str) -> str:
    base = os.path.join(parent, safe_name(name))
    path, n = base, 2
    while os.path.exists(path):
        path, n = f"{base} ({n})", n + 1
    return path


def folder_target(parent: str, name: str, own_folder: bool = True, loader_here: bool = False) -> Target:
    """own_folder — создать внутри parent папку с названием сборки; иначе ставить прямо в parent.
    loader_here — поставить загрузчик в папку versions этой папки игры."""
    if own_folder:
        return Target(game_dir=unique_dir(parent, name), loader_here=loader_here, name=name)
    return Target(game_dir=parent, fresh=folder_is_empty(parent), loader_here=loader_here, name=name)


def looks_like_launcher_dir(path: str) -> bool:
    """Папка игры, в которой лаунчер держит и версии (как .minecraft): туда загрузчик ставится в versions."""
    return any(os.path.exists(os.path.join(path, n)) for n in ("versions", "launcher_profiles.json"))


def free_space(path: str) -> Optional[int]:
    """Свободно на диске, где будет path (байт); None — не узнать."""
    import shutil
    probe = os.path.abspath(path)
    while probe and not os.path.exists(probe):
        parent = os.path.dirname(probe)
        if parent == probe:
            return None
        probe = parent
    try:
        return shutil.disk_usage(probe).free
    except OSError:
        return None


def folder_is_empty(path: str) -> bool:
    return not os.path.isdir(path) or not os.listdir(path)


def folder_has_mods(path: str) -> bool:
    mods = os.path.join(path, "mods")
    return os.path.isdir(mods) and any(n.lower().endswith((".jar", ".jar.disabled")) for n in os.listdir(mods))


def prism_target(instances_root: str, name: str, source: str = "prism") -> Target:
    instance = unique_dir(instances_root, name)
    return Target(game_dir=os.path.join(instance, "minecraft"), instance_dir=instance, source=source)


def official_target(minecraft_dir: str, name: str) -> Target:
    """Новая установка в Minecraft Launcher: своя папка игры в .minecraft/modpacks/<название>."""
    return Target(game_dir=unique_dir(os.path.join(minecraft_dir, "modpacks"), name), source="official",
                  minecraft_dir=minecraft_dir, name=name)


# Настройки новой сборки Prism — те же поля, что Prism пишет сам (Java и память — автоматически, по умолчанию)
PRISM_CFG_DEFAULTS = (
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
)


def prism_instance_cfg(name: str) -> str:
    """instance.cfg новой сборки Prism / MultiMC."""
    import uuid
    name = " ".join(str(name).split()) or "Modpack"  # Без переводов строк: это одна строка INI
    lines = ["[General]", "ConfigVersion=1.3", "InstanceType=OneSix", "iconKey=default", f"name={name}"]
    lines += [f"{key}={value}" for key, value in PRISM_CFG_DEFAULTS]
    lines.append(f"uuid={uuid.uuid4().hex}")
    return "\n".join(lines) + "\n"


def _prism_component(uid: str, version: str, session=None, **flags) -> Dict:
    """Компонент mmc-pack.json с теми же сведениями из справочника Prism, что лаунчер хранит сам (cached*)."""
    import launcher_pack
    component = {"uid": uid, "version": version, **flags}
    try:
        meta = launcher_pack.fetch_meta(uid, version, session)
    except Exception as e:  # Без сведений сборка тоже откроется — Prism допишет их сам
        logging.debug(f"Справочник Prism: {uid} {version}: {e}")
        return component
    component["cachedName"] = meta.get("name") or uid
    component["cachedVersion"] = version
    if meta.get("requires"):
        component["cachedRequires"] = meta["requires"]
    if meta.get("volatile"):
        component["cachedVolatile"] = True
    return component


def _prism_staging(instances_root: str) -> str:
    """
    Временная папка для новой сборки — рядом с instances, на том же диске (переименование мгновенное). Внутри
    instances нельзя: Prism считает сборкой любую папку там, даже с точкой в имени, и пишет в неё свой instance.cfg.
    """
    import uuid
    name = f".modupdater-new-{uuid.uuid4().hex[:12]}"
    parent = os.path.dirname(os.path.normpath(instances_root))
    if parent and parent != os.path.normpath(instances_root):
        try:
            probe = os.path.join(parent, name)
            os.makedirs(probe)
            os.rmdir(probe)
            if os.stat(parent).st_dev == os.stat(instances_root if os.path.isdir(instances_root) else parent).st_dev:
                return os.path.join(parent, name)
        except OSError:
            pass
    return os.path.join(instances_root, name)  # Рядом нельзя (нет прав) — внутри, как раньше


def write_prism_instance(target: Target, plan: PackPlan, session=None):
    """
    Новая сборка Prism / MultiMC: instance.cfg и mmc-pack.json (Minecraft, LWJGL, intermediary и загрузчик).
    Сборка собирается во временной папке рядом с instances и появляется в них одним переименованием — уже с
    настройками. Иначе Prism, который следит за папкой, увидит пустую папку, пропустит её и покажет сборку только
    после перезапуска.
    """
    import shutil

    import launcher_pack
    requires = launcher_pack.fetch_requires(launcher_pack.MINECRAFT, plan.game_version, session)  # Есть ли версия
    components = []
    for need in requires:
        version = need.get("equals") or need.get("suggests")
        if version:
            components.append(_prism_component(need["uid"], version, session, dependencyOnly=True))
    minecraft = _prism_component(launcher_pack.MINECRAFT, plan.game_version, session, important=True)
    minecraft.setdefault("cachedRequires", requires)
    components.append(minecraft)
    if plan.loader in ("fabric", "quilt"):
        components.append(_prism_component(launcher_pack.INTERMEDIARY, plan.game_version, session, dependencyOnly=True))
    if plan.loader and plan.loader_version:
        version = plan.loader_version
        if plan.loader == "forge":  # В справочнике Prism версия Forge — без версии игры: «47.2.0»
            import official_launcher
            version = official_launcher.forge_version(plan.game_version, version)
        components.append(_prism_component(launcher_pack.LOADER_UIDS[plan.loader], version, session))

    root = os.path.dirname(os.path.normpath(target.instance_dir))
    os.makedirs(root, exist_ok=True)
    game_name = os.path.basename(os.path.normpath(target.game_dir))
    staging = _prism_staging(root)
    os.makedirs(os.path.join(staging, game_name))
    try:
        with open(os.path.join(staging, "instance.cfg"), "w", encoding="utf-8", newline="\n") as f:
            f.write(prism_instance_cfg(target.name or plan.name or os.path.basename(target.instance_dir)))
        with open(os.path.join(staging, launcher_pack.PACK_NAME), "w", encoding="utf-8") as f:
            json.dump({"components": components, "formatVersion": 1}, f, indent=4, ensure_ascii=False)
        if os.path.exists(target.instance_dir):  # Пока качали справочник, папку с таким именем заняли
            target.instance_dir = unique_dir(root, os.path.basename(os.path.normpath(target.instance_dir)))
            target.game_dir = os.path.join(target.instance_dir, game_name)
        os.rename(staging, target.instance_dir)
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def prepare_target(target: Target, plan: PackPlan, session=None, progress=lambda text: None):
    """
    До файлов сборки: загрузчик (Minecraft Launcher или папка versions) и описание экземпляра лаунчера (Prism,
    MultiMC). Сначала загрузчик: если его не поставить, качать моды незачем. Modrinth App проверяется заранее.
    """
    import official_launcher
    if target.modrinth_root:
        import modrinth_app
        modrinth_app.check(target.modrinth_root)
    loader_dir = target.minecraft_dir or (target.game_dir if target.loader_here else None)
    if loader_dir and plan.loader:
        if not plan.loader_version:
            raise ValueError(tr("Не удалось узнать версию загрузчика {0} для Minecraft {1}", plan.loader,
                                plan.game_version))
        target.version_id = official_launcher.install_loader(loader_dir, plan.loader, plan.game_version,
                                                             plan.loader_version, session, progress)
    if target.instance_dir:  # Prism / MultiMC: сборка появляется в лаунчере сразу целиком
        write_prism_instance(target, plan, session)
    os.makedirs(target.game_dir, exist_ok=True)


def transfer(game_dir: str, kind: str, root: str, name: str, game_version: str, loader: Optional[str],
             loader_version: Optional[str], keep_source: bool = False, session=None,
             progress=lambda text: None) -> Target:
    """
    Переносит сборку из папки game_dir в новую сборку лаунчера kind: создаёт экземпляр с той же версией игры и
    загрузчиком, переносит (или копирует) моды, настройки и миры и регистрирует сборку в лаунчере.
    CurseForge App — архив для импорта (старая сборка остаётся на месте). Возвращает новую цель.
    """
    import shutil

    import exporters
    from maintenance import move_game_dir, movable_items
    from mod_updater_logic import get_latest_loader_version
    if loader and not loader_version:
        loader_version = get_latest_loader_version(loader, game_version)
    plan = versions_plan(name, game_version, loader, loader_version)
    target = make_target(kind, root, name)
    if target.curseforge_zip:
        progress(tr("Упаковываем архив для CurseForge App…"))
        manifest = exporters.build_curseforge_manifest(name, "", game_version, loader or "", loader_version or "", [])
        os.makedirs(os.path.dirname(target.curseforge_zip), exist_ok=True)
        exporters.write_curseforge_pack(target.curseforge_zip, manifest,
                                        [(os.path.join(game_dir, n), n) for n in movable_items(game_dir)])
        return target
    try:
        prepare_target(target, plan, session, progress)
    except BaseException:
        shutil.rmtree(target.instance_dir or target.game_dir, ignore_errors=True)  # Новая папка — убираем начатое
        raise
    progress(tr("Копируем сборку…") if keep_source else tr("Переносим сборку…"))
    move_game_dir(game_dir, target.game_dir, keep_source)
    register_target(target, plan)
    return target


def register_target(target: Target, plan: PackPlan):
    """После файлов сборки: новая установка в Minecraft Launcher, профиль в Modrinth App."""
    if target.minecraft_dir and target.version_id:
        import official_launcher
        target.launcher_id, _ = official_launcher.add_installation(target.minecraft_dir, target.name or plan.name,
                                                                   target.version_id, target.game_dir)
    if target.modrinth_root:
        import modrinth_app
        modrinth_app.add_profile(target.modrinth_root, target.game_dir, target.name or plan.name, plan.game_version,
                                 plan.loader, plan.loader_version)


def _prism_cfg_path(game_dir: str) -> Optional[str]:
    """instance.cfg сборки Prism / MultiMC по папке игры (None — это не их сборка)."""
    from game_runner import instance_dir
    folder = instance_dir(game_dir)
    if os.path.isfile(os.path.join(folder, "mmc-pack.json")) and os.path.isfile(os.path.join(folder, "instance.cfg")):
        return os.path.join(folder, "instance.cfg")
    return None


def _cfg_keys(text: str) -> set:
    return {line.split("=", 1)[0].strip() for line in text.splitlines() if "=" in line and not line.startswith(";")}


def missing_prism_cfg(game_dir: str) -> List[str]:
    """Каких полей не хватает в instance.cfg (сборки, поставленные старыми версиями программы)."""
    path = _prism_cfg_path(game_dir)
    if not path:
        return []
    with open(path, encoding="utf-8", errors="replace") as f:
        have = _cfg_keys(f.read())
    return [key for key, _ in PRISM_CFG_DEFAULTS if key not in have] + (["uuid"] if "uuid" not in have else [])


def complete_prism_cfg(game_dir: str) -> int:
    """
    Дописывает в секцию [General] instance.cfg недостающие поля со значениями по умолчанию. Заданные
    значения не меняются. Перед записью — копия файла. Возвращает, сколько полей добавлено.
    """
    import shutil
    import uuid
    path = _prism_cfg_path(game_dir)
    missing = missing_prism_cfg(game_dir)
    if not path or not missing:
        return 0
    defaults = dict(PRISM_CFG_DEFAULTS)
    defaults["uuid"] = uuid.uuid4().hex
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = f.read().splitlines()
    added = [f"{key}={defaults[key]}" for key in missing]
    general = next((i for i, line in enumerate(lines) if line.strip().lower() == "[general]"), None)
    if general is None:
        lines = ["[General]"] + added + lines
    else:
        end = next((i for i in range(general + 1, len(lines)) if lines[i].startswith("[")), len(lines))
        while end > general + 1 and not lines[end - 1].strip():
            end -= 1  # Пустые строки перед следующей секцией оставляем после добавленного
        lines[end:end] = added
    shutil.copy2(path, path + ".modupdater.bak")
    with open(path + ".tmp", "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    os.replace(path + ".tmp", path)
    logging.info(tr("Сборка Prism: в instance.cfg дописано полей — {0}", len(added)))
    return len(added)
