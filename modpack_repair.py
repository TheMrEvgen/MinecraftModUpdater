"""
Проверка и докачка поставленной сборки (без Qt).

Сборка сверяется со своим выпуском (тем, что поставлен, а не последним): файлы, которых нет на диске, и файлы,
у которых не совпала контрольная сумма, качаются заново. Выключенный мод остаётся выключенным. Пропавшие
настройки из сборки возвращаются, а изменённые пользователем — не трогаем. Миры не проверяются: в них играют.

Выделено из modpack_install.
"""
import json
import logging
import os
import zipfile
from dataclasses import dataclass, field
from typing import Callable, Dict, List, Optional

import modpack_install
from i18n import tr
from modpack_install import (
    InstallCancelled, PackFile, PackPlan, STATE_DIR, _abs, _check_hash, _on_disk, _override_members,
    download_files, download_pack, load_plan, load_state, pack_file, spread_datapacks,
    state_path,
)
from modpack_targets import complete_prism_cfg, missing_prism_cfg


# --- Проверка и докачка поставленной сборки ---
#
# Сборка сверяется со своим выпуском (тем, что поставлен, а не последним): файлы, которых нет на диске, и файлы,
# у которых не совпала контрольная сумма (оборванная или испорченная загрузка), качаются заново. Выключенный мод
# остаётся выключенным. Пропавшие настройки из сборки возвращаются, а изменённые пользователем — не трогаем.
# Миры не проверяются: в них играют, и они меняются.

def installed_plan(state: Dict, folder: str, session=None) -> PackPlan:
    """План поставленного выпуска: из сохранённого архива или скачанный заново из каталога."""
    archive = state.get("archive") or ""
    plan = None
    if archive and os.path.isfile(archive):
        try:
            plan = load_plan(archive)
        except (ValueError, OSError, zipfile.BadZipFile):
            plan = None
        if plan is not None and str(plan.version) != str(state.get("version") or ""):
            plan = None  # Архив от другого выпуска
    if plan is None:
        info = pack_file(state["project_id"], state)
        plan = load_plan(download_pack(info, folder, session))
        plan.source_file = info
    return plan


@dataclass
class RepairPlan:
    missing: List[PackFile]           # Файлов сборки нет на диске
    broken: List[PackFile]            # Есть, но контрольная сумма не совпала
    overrides: List[str]              # Пропавшие настройки из сборки
    manual: List[PackFile]            # Пропали файлы, которые автор разрешает качать только с сайта
    checked: int                      # Сколько файлов проверено
    prism_cfg: List[str] = field(default_factory=list)  # Недостающие поля instance.cfg сборки Prism / MultiMC

    @property
    def download(self) -> List[PackFile]:
        return self.missing + self.broken

    @property
    def empty(self) -> bool:
        return not (self.missing or self.broken or self.overrides or self.manual or self.prism_cfg)


def plan_repair(plan: PackPlan, game_dir: str, progress: Callable[[int, int, str], None] = lambda d, t, s: None,
                cancelled: Callable[[], bool] = lambda: False) -> RepairPlan:
    """Что не так со сборкой: каких файлов нет и какие испорчены (сверка по контрольным суммам)."""
    import manual_files
    files = [f for f in plan.files if not f.world]
    substitutes = manual_files.substitutes_of(game_dir)  # Заменённые похожим файлом с Modrinth — на месте
    missing, broken, manual = [], [], []
    for i, item in enumerate(files):
        if cancelled():
            raise InstallCancelled()
        progress(i, len(files), tr("Проверяем {0}", item.name or os.path.basename(item.path)))
        current = _on_disk(game_dir, item.path)
        if not current and substitutes.get(item.path) and _on_disk(game_dir, substitutes[item.path]):
            continue
        if not current:
            (missing if item.url else manual).append(item)
        elif item.url and item.hashes and not _check_hash(_abs(game_dir, current), item.hashes):
            broken.append(item)
    overrides = [r for r in sorted(_override_members(plan)) if not os.path.isfile(_abs(game_dir, r))]
    progress(len(files), len(files), tr("Проверка закончена"))
    return RepairPlan(missing, broken, overrides, manual, len(files), missing_prism_cfg(game_dir))


def apply_repair(repair: RepairPlan, plan: PackPlan, game_dir: str,
                 progress: Callable[[int, int, str], None] = lambda d, t, s: None,
                 cancelled: Callable[[], bool] = lambda: False, session=None, job=None) -> List[str]:
    """Качает недостающее и испорченное, возвращает пропавшие настройки. Возвращает ошибки (пустой — всё в порядке)."""
    import tempfile

    from mod_updater_logic import SESSION
    errors = []
    if repair.download:
        work = tempfile.mkdtemp(prefix="repair-", dir=os.path.join(game_dir, STATE_DIR) if os.path.isdir(
            os.path.join(game_dir, STATE_DIR)) else None)
        try:
            jobs = [(item, os.path.join(work, f"{i}.part")) for i, item in enumerate(repair.download)]
            failed = download_files(jobs, progress, cancelled, session or SESSION, job=job)
            for item, part in jobs:
                if item.path in failed:
                    errors.append(f"{item.path}: {failed[item.path]}")
                    continue
                relative = _on_disk(game_dir, item.path) or item.path  # Выключенный мод остаётся выключенным
                destination = _abs(game_dir, relative)
                os.makedirs(os.path.dirname(destination), exist_ok=True)
                os.replace(part, destination)
        finally:
            import shutil
            shutil.rmtree(work, ignore_errors=True)
    if repair.overrides:
        progress(len(repair.download), len(repair.download), tr("Возвращаем настройки сборки…"))
        members = _override_members(plan)
        with zipfile.ZipFile(plan.archive) as archive:
            for relative in repair.overrides:
                destination = _abs(game_dir, relative)
                os.makedirs(os.path.dirname(destination), exist_ok=True)
                with archive.open(members[relative]) as source, open(destination, "wb") as out:
                    out.write(source.read())
    if repair.prism_cfg:
        complete_prism_cfg(game_dir)
    picked = pick_manual_downloads(repair.manual, game_dir)
    repair.manual = [m for m in repair.manual if m not in picked]  # Остались — их всё ещё нужно скачать с сайта
    spread_datapacks(plan, game_dir)
    logging.info(tr("Сборка проверена: перекачано {0}, возвращено настроек {1}, ошибок {2}",
                    len(repair.download) - len(errors), len(repair.overrides), len(errors)))
    return errors


def pick_manual_downloads(items: List[PackFile], game_dir: str, folder: Optional[str] = None,
                          since: float = 0.0) -> List[PackFile]:
    """
    Файлы «только с сайта», которые пользователь скачал браузером: ищем их в папке «Загрузки» (по имени или по
    размеру и контрольной сумме) и кладём в сборку копией. Возвращает разложенные.
    """
    import manual_files
    found = manual_files.match_downloads(items, folder or modpack_install.downloads_folder(), since)
    picked = []
    for item in items:
        if item.path in found:
            manual_files.place(item, found[item.path], game_dir)
            picked.append(item)
    if picked:
        logging.info(tr("Сборка: из папки «Загрузки» взято файлов — {0}", len(picked)))
    return picked


def remember_source(game_dir: str, plan: PackPlan):
    """Дописывает к запомненной сборке, из какого архива и выпуска она (у установок старых версий этого нет)."""
    state = load_state(game_dir)
    if not state or str(state.get("version") or "") != str(plan.version):
        return
    state["archive"] = os.path.abspath(plan.archive)
    if (plan.source_file or {}).get("id"):
        state["file_id"] = plan.source_file["id"]
    with open(state_path(game_dir), "w", encoding="utf-8") as f:
        json.dump(state, f, ensure_ascii=False, indent=1)
