"""
Переход на новую версию программы, переписанную на Rust (без Qt).

Rust-версия выходит на GitHub с тегами «rust-v…» и файлами ModUpdater-rs.exe + ModUpdater-rs.exe.sha256
(собирает .github/workflows/rust.yml в ветке alpha). Python-обновление (self_update) их не видит: другой тег и имя файла.

Кому предлагаем:
- alpha («rust-v4.0.0-alpha.N») — никому, это рабочие сборки;
- beta / rc — тем, у кого стоит бета Python-версии;
- стабильную — всем.

Переход: скачиваем exe (с проверкой SHA-256), копию текущей программы кладём в папку настроек
(вернуться можно в любой момент), новую ставим на место старой — ярлыки и «Установка программ» продолжают работать.
"""
import os
import shutil
import subprocess
import sys
import time
from typing import Dict, List, Optional

from packaging.version import InvalidVersion, Version

import config as app_config
from i18n import tr
from mod_updater_logic import SESSION
from self_update import Release, parse_version

TAG_PREFIX = "rust-v"
EXE_ASSET = "ModUpdater-rs.exe"
CHECKSUM_ASSET = "ModUpdater-rs.exe.sha256"
CHECK_INTERVAL = 12 * 3600
REMIND_AFTER = 3 * 24 * 3600  # «Позже» — напомним через три дня
BACKUP_FOLDER = "python_version"


def rust_version(tag: str) -> Optional[Version]:
    if not (tag or "").startswith(TAG_PREFIX):
        return None
    try:
        return Version(tag[len(TAG_PREFIX):])
    except InvalidVersion:
        return None


def offered(version: Version, current: str) -> bool:
    """Предлагать ли этот выпуск: alpha — никогда, beta/rc — только бета-пользователям, стабильный — всем."""
    if version.is_devrelease or (version.pre and version.pre[0] == "a"):
        return False
    if version.is_prerelease:
        current_version = parse_version(current)
        return bool(current_version and current_version.is_prerelease)
    return True


def pick_release(releases: List[Dict], current: str) -> Optional[Release]:
    """Самый новый Rust-выпуск, который можно предложить, иначе None."""
    best = None
    for release in releases:
        if release.get("draft"):
            continue
        version = rust_version(release.get("tag_name") or "")
        if version is None or not offered(version, current):
            continue
        assets = {a.get("name"): a for a in release.get("assets") or []}
        if EXE_ASSET not in assets or CHECKSUM_ASSET not in assets:
            continue
        if best is None or version > best[0]:
            best = (version, release, assets)
    if best is None:
        return None
    _, release, assets = best
    return Release(
        version=str(release["tag_name"])[len(TAG_PREFIX):], tag=release["tag_name"], notes=release.get("body") or "",
        page_url=release.get("html_url") or "", exe_url=assets[EXE_ASSET]["browser_download_url"],
        checksum_url=assets[CHECKSUM_ASSET]["browser_download_url"], size=int(assets[EXE_ASSET].get("size") or 0),
        prerelease=bool(release.get("prerelease")))


def check(current: Optional[str] = None, repository: Optional[str] = None) -> Optional[Release]:
    """Rust-выпуск для предложения или None. Сетевые ошибки пробрасываются."""
    current = current or app_config.APP_VERSION
    repository = app_config.GITHUB_REPOSITORY if repository is None else repository
    if not repository:
        return None
    response = SESSION.get(f"https://api.github.com/repos/{repository}/releases", params={"per_page": 50},
                           headers={"Accept": "application/vnd.github+json"}, timeout=15)
    response.raise_for_status()
    return pick_release(response.json(), current)


def should_offer(release: Optional[Release], settings: Dict, now: Optional[float] = None) -> bool:
    """Показывать ли окно: не отказались от этой версии и не просили напомнить позже."""
    if release is None or settings.get("rust_offer_skip") == release.version:
        return False
    later = float(settings.get("rust_offer_later") or 0)
    return (now or time.time()) - later >= REMIND_AFTER


def needs_check(settings: Dict, now: Optional[float] = None) -> bool:
    last = float(settings.get("rust_offer_last_check") or 0)
    return (now or time.time()) - last >= CHECK_INTERVAL


def backup_dir() -> str:
    return os.path.join(app_config.CONFIG_DIR, BACKUP_FOLDER)


def migrate(new_exe: str, current_exe: str, current_version: str, data_dir: Optional[str] = None) -> str:
    """
    Ставит Rust-версию на место текущего .exe. Копия текущей программы остаётся в папке настроек — её путь возвращается.
    Прежняя копия настроек Rust-версии (если её уже пробовали) отодвигается: при первом запуске
    новая версия заново перенесёт сборки и настройки из нынешних.
    """
    import self_update
    data_dir = data_dir or app_config.CONFIG_DIR
    folder = os.path.join(data_dir, BACKUP_FOLDER)
    os.makedirs(folder, exist_ok=True)
    backup = os.path.join(folder, f"ModUpdater-{current_version}.exe")
    shutil.copy2(current_exe, backup)
    old_config = os.path.join(data_dir, "alpha", "config.json")
    if os.path.exists(old_config):
        os.replace(old_config, os.path.join(data_dir, "alpha", f"config.before-migration-{int(time.time())}.json"))
    self_update.replace_executable(new_exe, current_exe)
    return backup


def launch(exe: str) -> subprocess.Popen:
    """Запуск новой версии отдельным процессом (без флагов перезапуска Python-версии)."""
    flags = (subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP) if sys.platform == "win32" else 0
    return subprocess.Popen([exe], creationflags=flags, close_fds=True,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def size_text(size: int) -> str:
    return tr("{0} МБ", f"{size / 1024 / 1024:.0f}") if size else "—"
