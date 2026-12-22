"""
«Ускорить сборку» (без Qt): моды оптимизации, которых в сборке ещё нет, с версией для её игры и загрузчика.

Список — проверенные временем моды Modrinth, которые ускоряют игру и не меняют её поведение. Для каждого
проверяется: есть ли версия для этой версии Minecraft и загрузчика, не стоит ли он уже и не конфликтует ли с
установленным (Sodium с OptiFine, Sodium с Embeddium — см. view_model.KNOWN_CONFLICTS).
"""
import concurrent.futures
import json
import logging
from typing import Dict, Iterable, List, Optional

from game_compat import compatible_game_versions
from i18n import tr

# slug на Modrinth → чем помогает. Порядок — по пользе: сначала то, что даёт больше всего.
FABRIC = {
    "sodium": tr("новый движок отрисовки — главный прирост FPS"),
    "lithium": tr("ускоряет физику, мобов и мир — меньше лагов на сервере и в одиночной игре"),
    "ferrite-core": tr("заметно меньше расход памяти"),
    "modernfix": tr("быстрее запуск игры и меньше памяти в больших сборках"),
    "entityculling": tr("не рисует мобов и сундуки за стенами"),
    "immediatelyfast": tr("ускоряет отрисовку интерфейса, текста и предметов"),
    "moreculling": tr("не рисует скрытые блоки и листву"),
    "dynamic-fps": tr("снижает FPS, когда окно свёрнуто, — компьютер не греется зря"),
    "ebe": tr("быстрее отрисовка сундуков, табличек и кроватей"),
    "badoptimizations": tr("мелкие оптимизации отрисовки"),
}
NEOFORGE = {
    "sodium": FABRIC["sodium"],
    "lithium": FABRIC["lithium"],
    "ferrite-core": FABRIC["ferrite-core"],
    "modernfix": FABRIC["modernfix"],
    "entityculling": FABRIC["entityculling"],
    "immediatelyfast": FABRIC["immediatelyfast"],
    "dynamic-fps": FABRIC["dynamic-fps"],
    "badoptimizations": FABRIC["badoptimizations"],
}
FORGE = {"embeddium": tr("движок отрисовки на основе Sodium — главный прирост FPS"),
         **{k: v for k, v in NEOFORGE.items() if k not in ("sodium", "lithium")}}
BY_LOADER = {"fabric": FABRIC, "quilt": FABRIC, "neoforge": NEOFORGE, "forge": FORGE}


def _installed_ids(entries: Iterable[Dict]) -> tuple:
    """(project_id, slug и названия) установленных включённых модов — чтобы не предлагать уже стоящее."""
    ids, names = set(), set()
    for entry in entries:
        if not entry.get("filepath") or entry.get("disabled"):
            continue
        for key in ("project_id", "slug"):
            if entry.get(key):
                ids.add(str(entry[key]).lower())
        names.add("".join(ch for ch in str(entry.get("name") or "").lower() if ch.isalnum()))
    return ids, names


def candidates(game_version: str, loader: Optional[str], entries: Iterable[Dict], session=None) -> List[Dict]:
    """
    Что можно добавить: [{"project_id", "slug", "title", "why", "icon_url"}] — только моды с версией для этой игры
    и загрузчика, которых в сборке нет и которые не конфликтуют с установленными.
    """
    from mod_updater_logic import MODRINTH_API_BASE, SESSION
    from view_model import KNOWN_CONFLICTS, _conflict_ids
    session = session or SESSION
    wanted = BY_LOADER.get(loader or "")
    if not wanted or not game_version:
        return []
    entries = list(entries)
    installed, names = _installed_ids(entries)
    present = set()
    for entry in entries:
        if entry.get("filepath") and not entry.get("disabled"):
            present |= _conflict_ids(entry)
    response = session.get(f"{MODRINTH_API_BASE}/projects", params={"ids": json.dumps(list(wanted))}, timeout=20)
    response.raise_for_status()
    projects = {p["slug"]: p for p in response.json() or []}
    result = []
    for slug, why in wanted.items():
        project = projects.get(slug)
        if not project:
            continue
        title_key = "".join(ch for ch in str(project.get("title") or "").lower() if ch.isalnum())
        if slug in installed or project["id"].lower() in installed or title_key in names:
            continue  # Уже стоит
        if any((a == slug and b in present) or (b == slug and a in present) for a, b in KNOWN_CONFLICTS):
            continue  # Конфликтует с установленным (например, Sodium с OptiFine)
        result.append({"project_id": project["id"], "slug": slug, "title": project.get("title") or slug,
                       "why": why, "icon_url": project.get("icon_url")})

    def has_version(item):
        params = {"game_versions": json.dumps(compatible_game_versions(game_version)), "loaders": json.dumps([loader])}
        try:
            r = session.get(f"{MODRINTH_API_BASE}/project/{item['project_id']}/version", params=params, timeout=20)
            r.raise_for_status()
            return bool(r.json())
        except Exception as e:
            logging.debug(f"Оптимизация {item['slug']}: версия не проверена: {e}")
            return False

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        ok = list(pool.map(has_version, result))
    chosen = [item for item, good in zip(result, ok) if good]
    # Sodium и Embeddium — одно и то же: если предлагаем один, второй не нужен
    if any(c["slug"] == "sodium" for c in chosen):
        chosen = [c for c in chosen if c["slug"] != "embeddium"]
    return chosen
