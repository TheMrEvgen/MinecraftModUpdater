"""
Сервер одной кнопкой из готовой сборки каталога (без Qt).

  * у сборки CurseForge есть официальный серверный пакет от автора — берём его (автор знает лучше);
  * иначе собираем сами в пустую папку:
      - файлы сборки, нужные серверу: у Modrinth (.mrpack) это записано в самой сборке (env.server), у CurseForge —
        узнаём по Modrinth (тот же файл по SHA-1 → у проекта server_side = unsupported — только для клиента);
      - настройки сборки: overrides и server-overrides (client-overrides — нет);
      - серверный загрузчик и скрипты запуска — как в «Сборке для сервера» (server_pack): Fabric — готовый
        серверный jar и start.bat, Forge/NeoForge — установщик и install.bat, затем run.bat.
EULA Minecraft программа не принимает: это решение владельца сервера.
"""
import json
import logging
import os
import zipfile
from dataclasses import dataclass, field
from typing import Callable, Dict, List, Optional

from i18n import tr

CLIENT_ONLY = "unsupported"


@dataclass
class ServerResult:
    folder: str
    mods: int = 0
    official: bool = False                   # Взят официальный серверный пакет автора
    launcher: str = ""                       # start.bat / install.bat / README
    client_only: List[str] = field(default_factory=list)
    errors: List[str] = field(default_factory=list)


def _official_server_pack(source_file: Optional[Dict], project_id: str) -> Optional[Dict]:
    """Официальный серверный пакет выпуска CurseForge: {"url", "filename"} или None."""
    import curseforge
    if not source_file or not source_file.get("id") or not curseforge.is_curseforge(project_id):
        return None
    mod = curseforge.mod_id(project_id)
    data = curseforge._get(f"/mods/{mod}/files/{source_file['id']}").get("data") or {}
    server_id = data.get("serverPackFileId")
    if not server_id:
        return None
    server = curseforge._get(f"/mods/{mod}/files/{server_id}").get("data") or {}
    if not server.get("downloadUrl"):
        return None
    return {"url": server["downloadUrl"], "filename": server.get("fileName") or "server.zip"}


def _mrpack_server_files(plan) -> List:
    """Файлы .mrpack, нужные серверу: env.server не «unsupported» (в том числе только серверные — их нет в plan)."""
    from modpack_install import PackFile
    from scanner import read_mrpack
    result = []
    for item in read_mrpack(plan.archive).get("files") or []:
        env = item.get("env") or {}
        path = str(item.get("path", "")).replace("\\", "/")
        if env.get("server") == CLIENT_ONLY or not item.get("downloads") or not path \
                or path.startswith("/") or ".." in path.split("/"):
            continue
        result.append(PackFile(path, item["downloads"][0], dict(item.get("hashes") or {}),
                               int(item.get("fileSize") or 0), name=os.path.basename(path)))
    return result


def client_only_by_modrinth(files: List, session=None) -> set:
    """Пути файлов, которые на Modrinth помечены «только для клиента» (поиск того же файла по SHA-1)."""
    from mod_updater_logic import MODRINTH_API_BASE, SESSION
    session = session or SESSION
    by_sha = {f.hashes["sha1"].lower(): f for f in files if (f.hashes or {}).get("sha1")}
    if not by_sha:
        return set()
    response = session.post(f"{MODRINTH_API_BASE}/version_files", json={"hashes": list(by_sha), "algorithm": "sha1"},
                            timeout=30)
    response.raise_for_status()
    versions = response.json() or {}
    project_ids = {v.get("project_id") for v in versions.values() if v.get("project_id")}
    if not project_ids:
        return set()
    response = session.get(f"{MODRINTH_API_BASE}/projects", params={"ids": json.dumps(sorted(project_ids))},
                           timeout=30)
    response.raise_for_status()
    client_only = {p["id"] for p in response.json() or [] if p.get("server_side") == CLIENT_ONLY}
    return {by_sha[sha].path for sha, v in versions.items() if v.get("project_id") in client_only and sha in by_sha}


def server_files(plan, session=None) -> tuple:
    """
    (файлы для сервера, названия убранных «только для клиента»). У .mrpack сначала разметка сборки (env.server), но
    авторы часто ставят всем модам «required» — поэтому и там, как у CurseForge, сверяемся с Modrinth.
    """
    if plan.kind == "mrpack":
        files = _mrpack_server_files(plan)
        kept = {f.path for f in files}
        dropped = [f.name or os.path.basename(f.path) for f in plan.files if f.path not in kept]
    else:
        files, dropped = [f for f in plan.files if f.url and not f.world], []
    try:
        client = client_only_by_modrinth(files, session)
    except Exception as e:  # Без Modrinth — ставим всё; README подскажет, что убрать, если сервер не запустится
        logging.warning(tr("Сервер из сборки: не удалось узнать клиентские моды: {0}", e))
        client = set()
    dropped += [f.name or os.path.basename(f.path) for f in files if f.path in client]
    return [f for f in files if f.path not in client], sorted(set(dropped), key=str.lower)


def _extract(plan, folder: str, prefixes: List[str]):
    root = os.path.realpath(folder)
    with zipfile.ZipFile(plan.archive) as archive:
        for member in archive.infolist():
            prefix = next((p for p in prefixes if member.filename.startswith(p)), None)
            if not prefix or member.is_dir():
                continue
            relative = member.filename[len(prefix):]
            destination = os.path.realpath(os.path.join(folder, relative))
            if not relative or not destination.startswith(root + os.sep):
                continue
            os.makedirs(os.path.dirname(destination), exist_ok=True)
            with archive.open(member) as source, open(destination, "wb") as out:
                out.write(source.read())


def build(plan, project_id: str, folder: str, memory_mb: int = 4096,
          progress: Callable[[int, int, str], None] = lambda d, t, s: None,
          cancelled: Callable[[], bool] = lambda: False, session=None, job=None) -> ServerResult:
    """Собирает сервер сборки plan в пустую папку folder. ValueError — папка не пустая."""
    import server_pack
    from modpack_install import _abs, download_files, folder_is_empty
    from mod_updater_logic import SESSION
    session = session or SESSION
    if not folder_is_empty(folder):
        raise ValueError(tr("Папка для сервера должна быть пустой: {0}", folder))
    os.makedirs(folder, exist_ok=True)
    result = ServerResult(folder)

    official = None
    try:
        official = _official_server_pack(plan.source_file, project_id)
    except Exception as e:
        logging.debug(f"Серверный пакет CurseForge не найден: {e}")
    if official:
        progress(0, 1, tr("Скачиваем официальный серверный пакет {0}…", official["filename"]))
        archive = os.path.join(folder, official["filename"])
        server_pack._download(official["url"], archive, session)
        with zipfile.ZipFile(archive) as z:
            root = os.path.realpath(folder)
            for member in z.infolist():
                destination = os.path.realpath(os.path.join(folder, member.filename))
                if destination.startswith(root + os.sep) and not member.is_dir():
                    os.makedirs(os.path.dirname(destination), exist_ok=True)
                    with z.open(member) as source, open(destination, "wb") as out:
                        out.write(source.read())
        os.remove(archive)
        result.official, result.launcher = True, "README"
        return result

    progress(0, 1, tr("Выясняем, какие файлы нужны серверу…"))
    files, result.client_only = server_files(plan, session)
    jobs = [(f, _abs(folder, f.path) + ".part") for f in files]
    failed = download_files(jobs, progress, cancelled, session, job=job)
    for item, part in jobs:
        if item.path in failed:
            result.errors.append(f"{item.path}: {failed[item.path]}")
        elif os.path.exists(part):
            os.replace(part, part[:-len(".part")])
    result.mods = sum(1 for f in files if f.path.startswith("mods/") and f.path not in failed)
    progress(len(jobs), len(jobs), tr("Распаковываем настройки сборки…"))
    # Настройки сборки: у .mrpack — общие и серверные (клиентские — нет), у CurseForge — overrides
    _extract(plan, folder, ["overrides/", "server-overrides/"] if plan.kind == "mrpack" else plan.overrides)

    memory_gb = max(2, round(memory_mb / 1024))
    progress(len(jobs), len(jobs), tr("Скачиваем сервер {0}…", plan.loader or ""))
    try:
        if plan.loader == "fabric":
            result.launcher = server_pack._fabric_server(folder, plan.game_version, plan.loader_version or "",
                                                         memory_gb, session)
        elif plan.loader in server_pack.INSTALLERS:
            result.launcher = server_pack._installer_server(folder, plan.loader, plan.game_version,
                                                            plan.loader_version or "", memory_gb, session)
        else:
            result.launcher = "README"
    except Exception as e:
        result.launcher = "README"
        result.errors.append(tr("Сервер {0} не скачан ({1}) — поставьте его сами по инструкции.", plan.loader, e))
    server_pack._write(os.path.join(folder, "README_SERVER.txt"),
                       server_pack._readme(plan.loader or "", plan.game_version or "", plan.loader_version or "",
                                           result.launcher, result.client_only))
    logging.info(tr("Сервер из сборки «{0}»: {1} модов → {2}", plan.name, result.mods, folder))
    return result
