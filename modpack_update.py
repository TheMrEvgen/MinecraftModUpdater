"""
Обновление поставленной сборки до новой версии (без Qt).

При установке рядом со сборкой запоминается, какие файлы принадлежат ей (modpack_install.STATE_FILE): файлы сборки
и хэши распакованных настроек. Обновление меняет только их: моды, которые пользователь добавил сам, остаются,
а настройку из сборки перезаписываем, только если пользователь её не менял. Выключенный мод сборки остаётся
выключенным. Всё заменённое и удалённое уходит в бэкап, обновление можно отменить.

Выделено из modpack_install.
"""
import hashlib
import json
import os
import re
import zipfile
from dataclasses import dataclass, field
from typing import Callable, Dict, List, Optional

import modpack_install
from i18n import tr
from modpack_install import (
    DISABLED, PackFile, PackPlan, ProgressCallback, STATE_DIR, UPDATES_DIR, _abs, _check_hash, _on_disk,
    _override_members, _sha1, download_files, load_state, same_version, save_state, state_path, unpack_world,
)


@dataclass
class UpdatePlan:
    download: List[PackFile]          # Новые и изменившиеся файлы сборки
    remove: List[str]                 # Файлы старой версии, которых в новой нет (как лежат на диске)
    overrides: List[str]              # Настройки, которые запишем: новые или не изменённые пользователем
    kept: List[str]                   # Настройки, которые пользователь менял, — остаются его
    user_mods: List[str]              # Моды, добавленные пользователем, — не трогаем
    replaced: List[str] = field(default_factory=list)  # Файлы, которые уже есть, но в новой версии другие

    @property
    def empty(self) -> bool:
        return not (self.download or self.remove or self.overrides)


def plan_update(state: Dict, plan: PackPlan, game_dir: str) -> UpdatePlan:
    old_files = set(state.get("files") or [])
    new_paths = {f.path for f in plan.files}
    download, replaced = [], []
    for item in plan.files:
        if not item.url:
            continue
        if item.world:  # Карту, поставленную раньше, не трогаем: в ней играют. Новую — добавим
            if item.path not in old_files:
                download.append(item)
            continue
        current = _on_disk(game_dir, item.path)
        if not current or not item.hashes or not _check_hash(_abs(game_dir, current), item.hashes):
            download.append(item)
            if current:
                replaced.append(item.path)
    remove = sorted(filter(None, (_on_disk(game_dir, p) for p in old_files - new_paths)))
    substitutes = state.get("substitutes") or {}  # Похожие файлы с Modrinth вместо ушедших из сборки — тоже убрать
    remove += sorted(filter(None, (_on_disk(game_dir, substitutes[p]) for p in old_files - new_paths
                                   if p in substitutes)))
    known = state.get("overrides") or {}
    write, kept = [], []
    members = _override_members(plan)
    with zipfile.ZipFile(plan.archive) as archive:
        for relative in sorted(members):
            path = _abs(game_dir, relative)
            if not os.path.isfile(path):
                write.append(relative)
                continue
            current = _sha1(path)
            if current == hashlib.sha1(archive.read(members[relative])).hexdigest():
                continue  # В новой версии та же настройка
            (write if known.get(relative) == current else kept).append(relative)
    user_mods = []
    mods_dir = os.path.join(game_dir, "mods")
    if os.path.isdir(mods_dir):
        for name in sorted(os.listdir(mods_dir)):
            relative = "mods/" + (name[:-len(DISABLED)] if name.endswith(DISABLED) else name)
            if relative.endswith(".jar") and relative not in old_files and relative not in new_paths:
                user_mods.append(name)
    return UpdatePlan(download, remove, write, kept, user_mods, replaced)


def _mod_key(file_name: str) -> str:
    """Имя мода без версии: «sodium-fabric-0.6.13+mc1.21.1.jar» → «sodium-fabric»."""
    name = os.path.basename(file_name).lower()
    for ending in (DISABLED, ".jar", ".zip"):
        if name.endswith(ending):
            name = name[:-len(ending)]
    return re.split(r"[-_+ ]v?\d", name)[0].strip("-_ ") or name


def describe_update(update: UpdatePlan) -> Dict[str, List]:
    """
    Состав обновления сборки: added — новые файлы, updated — (было, стало) для файлов, которые меняются на новую
    версию, removed — что уходит из сборки. Старый и новый файл одного мода узнаются по имени без версии.
    """
    removed = {(_mod_key(p), os.path.dirname(p)): p for p in update.remove}
    added, updated = [], []
    for item in update.download:
        title = item.name if item.name and "." not in item.name[-5:] else os.path.basename(item.path)
        key = (_mod_key(item.path), os.path.dirname(item.path))
        if key in removed:
            updated.append((os.path.basename(removed.pop(key)), os.path.basename(item.path)))
        elif update.replaced and item.path in update.replaced:
            updated.append((os.path.basename(item.path), tr("{0} (файл изменился)", os.path.basename(item.path))))
        else:
            added.append(title)
    return {"added": sorted(added, key=str.lower), "updated": sorted(updated, key=lambda p: p[0].lower()),
            "removed": sorted((os.path.basename(p) for p in removed.values()), key=str.lower)}


def apply_update(update: UpdatePlan, plan: PackPlan, game_dir: str, progress: ProgressCallback = lambda d, t, s: None,
                 cancelled: Callable[[], bool] = lambda: False, session=None, job=None) -> str:
    """
    Обновляет сборку по плану и возвращает папку бэкапа (для undo_update). Если хоть один файл не скачался,
    или обновление отменили, всё уже сделанное откатывается и сборка остаётся прежней.
    """
    import datetime
    import shutil
    from mod_updater_logic import SESSION
    session = session or SESSION
    previous = load_state(game_dir) or {}
    stamp = datetime.datetime.now().strftime("%Y-%m-%d_%H-%M-%S_%f")
    backup = os.path.join(game_dir, STATE_DIR, UPDATES_DIR, stamp)
    os.makedirs(backup)
    journal = {"created": stamp, "from": previous.get("version"), "to": plan.version,
               "added": [], "backed_up": [], "worlds": [], "state": previous}

    def save_journal():
        with open(os.path.join(backup, "journal.json"), "w", encoding="utf-8") as f:
            json.dump(journal, f, ensure_ascii=False, indent=1)

    def move_aside(relative: str):
        if os.path.exists(_abs(game_dir, relative)):
            target = _abs(backup, relative)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            shutil.move(_abs(game_dir, relative), target)
            journal["backed_up"].append(relative)

    def put(relative: str, data: bytes):
        current = _on_disk(game_dir, relative)
        if current:
            move_aside(current)
            relative = current  # Выключенный пользователем мод остаётся выключенным
        destination = _abs(game_dir, relative)
        os.makedirs(os.path.dirname(destination), exist_ok=True)
        with open(destination, "wb") as f:
            f.write(data)
        journal["added"].append(relative)

    save_journal()
    try:
        # Сначала всё скачиваем — в папке игры пока ничего не меняется
        jobs = [(item, os.path.join(backup, f"{i}.part")) for i, item in enumerate(update.download)]
        failed = download_files(jobs, progress, cancelled, session, job=job)
        if failed:
            raise ValueError("\n".join(f"{path}: {error}" for path, error in list(failed.items())[:12]))
        progress(len(update.download), len(update.download), tr("Обновляем файлы сборки…"))
        for item, part in jobs:
            if item.world:
                for world in unpack_world(part, os.path.join(game_dir, "saves"), os.path.basename(item.path)):
                    journal["worlds"].append(os.path.relpath(world, game_dir).replace(os.sep, "/"))
            else:
                with open(part, "rb") as f:
                    put(item.path, f.read())
            os.remove(part)
        for relative in update.remove:
            move_aside(relative)
        members = _override_members(plan)
        with zipfile.ZipFile(plan.archive) as archive:
            for relative in update.overrides:
                with archive.open(members[relative]) as source:
                    put(relative, source.read())
        save_journal()
    except BaseException:
        save_journal()
        undo_update(backup, game_dir)
        raise
    save_state(plan, previous.get("project_id", ""), game_dir, previous.get("title", ""))
    return backup


def undo_update(backup: str, game_dir: str):
    """Возвращает сборку к состоянию до обновления: новые файлы удаляются, прежние возвращаются из бэкапа."""
    import shutil
    with open(os.path.join(backup, "journal.json"), "r", encoding="utf-8") as f:
        journal = json.load(f)
    for relative in journal.get("added", []):
        if os.path.isfile(_abs(game_dir, relative)):
            os.remove(_abs(game_dir, relative))
    for relative in journal.get("worlds", []):  # Карты, распакованные этим обновлением
        shutil.rmtree(_abs(game_dir, relative), ignore_errors=True)
    for relative in journal.get("backed_up", []):
        if os.path.exists(_abs(backup, relative)):
            os.makedirs(os.path.dirname(_abs(game_dir, relative)), exist_ok=True)
            shutil.move(_abs(backup, relative), _abs(game_dir, relative))
    if journal.get("state"):
        with open(state_path(game_dir), "w", encoding="utf-8") as f:
            json.dump(journal["state"], f, ensure_ascii=False, indent=1)
    shutil.rmtree(backup, ignore_errors=True)


def check_update(game_dir: str) -> Optional[Dict]:
    """Вышла ли новая версия сборки: {"state", "latest"} или None (сборка не из каталога или уже новая)."""
    state = load_state(game_dir)
    if not state:
        return None
    latest = modpack_install.latest_pack_file(state["project_id"])
    if latest.get("version") and not same_version(state, latest):
        return {"state": state, "latest": latest}
    return None
