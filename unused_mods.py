"""
Лишние моды (без Qt): библиотеки, которые не нужны ни одному установленному моду.

Нейросеть тут не нужна — в каждом моде записано, от чего он зависит:
  * Fabric / Quilt — depends (и recommends) в fabric.mod.json / quilt.mod.json, свой id и provides;
    Fabric API отдаёт id всех своих модулей из вложенных jar (META-INF/jars);
  * Forge / NeoForge — [[dependencies.<мод>]] в META-INF/mods.toml / neoforge.mods.toml и modId.
Плюс связи с Modrinth/CurseForge (зависимости версий). Библиотека — мод с категорией «library» в каталоге или
из списка известных библиотек. Если её id не упоминает ни один другой включённый мод — она, скорее всего, лишняя.
«Скорее всего»: библиотеку могут использовать ресурспаки, шейдеры или вы сами — поэтому программа только
подсказывает, а выключает пользователь (выключение обратимо).
"""
import json
import os
import zipfile
from dataclasses import dataclass, field
from typing import Dict, Iterable, List, Set

try:
    import tomllib
except ImportError:  # Python < 3.11
    tomllib = None

from i18n import tr

# Не моды: загрузчики, игра и Java — от них зависят все
IGNORED_DEPENDENCIES = {"minecraft", "java", "fabricloader", "fabric-loader", "quilt_loader", "forge", "neoforge",
                        "mixinextras"}
# Известные библиотеки (id мода) — на случай, если у мода нет категории «library» в каталоге
KNOWN_LIBRARIES = {
    "fabric-api", "fabric", "qsl", "quilted_fabric_api", "cloth-config", "cloth_config", "cloth-config2",
    "architectury", "yet_another_config_lib_v3", "yacl", "geckolib", "geckolib3", "owo", "owo-lib",
    "fabric-language-kotlin", "kotlinforforge", "forgeconfigapiport", "balm", "puzzleslib", "collective",
    "cristellib", "resourcefullib", "resourcefulconfig", "bookshelf", "moonlight", "playeranimator",
    "player-animator", "curios", "trinkets", "cardinal-components", "cardinal-components-base", "libipn",
    "midnightlib", "lithostitched", "terrablender", "citadel", "sophisticatedcore", "kotlinlibraries",
    "fzzy_config", "konkrete", "melody", "iceberg", "framework", "glitchcore", "bclib",
    "creativecore", "supermartijn642corelib", "supermartijn642configlib", "placebo", "zeta", "jamlib",
    "satin", "lambdynamiclights_api", "cicada", "athena", "blueprint", "coroutil", "azurelib", "smartbrainlib",
}
# Fabric API раньше назывался «fabric» — моды до сих пор зависят от обоих id
ALIASES = {"fabric": "fabric-api", "fabric-api": "fabric"}


@dataclass
class JarInfo:
    ids: Set[str] = field(default_factory=set)       # Какие id мод даёт (свой, provides, вложенные модули)
    own: Set[str] = field(default_factory=set)       # Собственные id (без вложенных jar) — по ним видно, что это за мод
    nested: Set[str] = field(default_factory=set)    # id модулей и библиотек, вложенных в jar
    depends: Set[str] = field(default_factory=set)   # От каких id зависит (обязательно или по желанию)
    readable: bool = False                           # Метаданные прочитаны


_CACHE: Dict[tuple, JarInfo] = {}


def _ids(values) -> Set[str]:
    """Список id в метаданных бывает строками или объектами {"id": …}."""
    result = set()
    for value in values or []:
        if isinstance(value, dict):
            value = value.get("id")
        if value:
            result.add(str(value).lower())
    return result


def _fabric(data: Dict, info: JarInfo):
    if data.get("id"):
        info.ids.add(str(data["id"]).lower())
    info.ids |= _ids(data.get("provides"))
    for key in ("depends", "recommends"):
        info.depends |= {str(k).lower() for k in (data.get(key) or {})}


def _quilt(data: Dict, info: JarInfo):
    loader = data.get("quilt_loader") or {}
    if loader.get("id"):
        info.ids.add(str(loader["id"]).lower())
    info.ids |= _ids(loader.get("provides"))
    info.depends |= _ids(loader.get("depends"))


def _toml(data: Dict, info: JarInfo):
    info.ids |= {str(m.get("modId")).lower() for m in data.get("mods") or [] if m.get("modId")}
    for deps in (data.get("dependencies") or {}).values():
        if isinstance(deps, list):
            info.depends |= {str(d.get("modId")).lower() for d in deps if isinstance(d, dict) and d.get("modId")}


def _read_zip(z: zipfile.ZipFile, info: JarInfo, depth: int = 0):
    names = set(z.namelist())
    if "fabric.mod.json" in names:
        data = json.loads(z.read("fabric.mod.json").decode("utf-8", errors="ignore"), strict=False)
        _fabric(data, info)
        info.readable = True
        if depth == 0:  # Вложенные модули (Fabric API): их id тоже «даёт» этот jar
            for nested in data.get("jars") or []:
                path = nested.get("file") if isinstance(nested, dict) else None
                if path in names:
                    try:
                        import io
                        with zipfile.ZipFile(io.BytesIO(z.read(path))) as inner:
                            sub = JarInfo()
                            _read_zip(inner, sub, depth + 1)
                            info.nested |= sub.ids
                    except (zipfile.BadZipFile, ValueError, OSError):
                        pass
    if "quilt.mod.json" in names:
        _quilt(json.loads(z.read("quilt.mod.json").decode("utf-8", errors="ignore"), strict=False), info)
        info.readable = True
    for toml_path in ("META-INF/neoforge.mods.toml", "META-INF/mods.toml"):
        if toml_path in names and tomllib:
            try:
                _toml(tomllib.loads(z.read(toml_path).decode("utf-8", errors="ignore")), info)
                info.readable = True
            except Exception:
                pass


def read_jar(path: str) -> JarInfo:
    """id и зависимости мода из его метаданных (кэш — по пути, размеру и времени изменения)."""
    try:
        stat = os.stat(path)
    except OSError:
        return JarInfo()
    key = (os.path.normcase(path), stat.st_size, stat.st_mtime)
    if key not in _CACHE:
        info = JarInfo()
        try:
            with zipfile.ZipFile(path) as z:
                _read_zip(z, info)
        except (OSError, zipfile.BadZipFile, json.JSONDecodeError, UnicodeDecodeError):
            pass
        info.own = set(info.ids)
        info.ids |= info.nested
        info.depends -= IGNORED_DEPENDENCIES
        info.depends -= info.ids  # Модули одного jar зависят друг от друга — это не «чужая» зависимость
        _CACHE[key] = info
    return _CACHE[key]


LOADER_CATEGORIES = {"fabric", "quilt", "forge", "neoforge", "liteloader", "modloader", "rift"}


def is_library(entry: Dict, info: JarInfo) -> bool:
    """
    Библиотека: известная по id или с единственной категорией «library» в каталоге. Моды, которые отмечают себя
    библиотекой вместе с другими категориями (More Culling: library + optimization), — сами по себе полезны.
    Сверяем собственные id: мод с библиотекой внутри (Simple HUD с Cloth Config) — не библиотека.
    """
    categories = {c for c in entry.get("categories") or [] if c not in LOADER_CATEGORIES}
    return categories == {"library"} or bool(info.own & KNOWN_LIBRARIES)


@dataclass
class Unused:
    entry: Dict
    reason: str


def find_unused(entries: Iterable[Dict]) -> List[Unused]:
    """
    Включённые библиотеки, которые не нужны ни одному другому включённому моду — ни по метаданным jar, ни по
    зависимостям из каталога. Библиотеки, у которых не удалось прочитать метаданные, не трогаем.
    """
    mods = [e for e in entries if e.get("filepath") and not e.get("disabled")
            and str(e["filepath"]).lower().endswith(".jar") and os.path.isfile(e["filepath"])]
    unique, seen = [], set()
    for entry in mods:
        key = os.path.normcase(entry["filepath"])
        if key not in seen:
            seen.add(key)
            unique.append(entry)
    infos = {id(e): read_jar(e["filepath"]) for e in unique}
    result = []
    for lib in unique:
        info = infos[id(lib)]
        if not info.readable or not info.ids or not is_library(lib, info):
            continue
        wanted = info.ids | {ALIASES[i] for i in info.ids if i in ALIASES}
        used_by = []
        for other in unique:
            if other is lib:
                continue
            other_info = infos[id(other)]
            by_jar = bool(other_info.depends & wanted)
            by_catalog = bool(lib.get("project_id")) and any(
                d.get("project_id") == lib["project_id"] and d.get("type") in ("required", "optional")
                for d in other.get("dependencies") or [])
            if by_jar or by_catalog:
                used_by.append(other.get("name") or os.path.basename(other["filepath"]))
                break
        if not used_by:
            result.append(Unused(lib, tr("похоже, лишняя библиотека: ни один мод в сборке её не использует")))
    return result


def unused_files(entries: Iterable[Dict]) -> Dict[str, str]:
    """{файл: пояснение} лишних библиотек. Только читает — можно вызывать в фоновом потоке."""
    return {os.path.normcase(u.entry["filepath"]): u.reason for u in find_unused(entries)}


def apply_marks(entries: Iterable[Dict], found: Dict[str, str]) -> List[Dict]:
    """
    Ставит пометку entry["_unused"] лишним библиотекам и снимает с остальных. Один файл бывает в списке несколькими
    записями (мод и зависимость другого мода) — метим по файлу. Возвращает помеченные (по одной на файл).
    """
    marked, seen = [], set()
    for entry in entries:
        key = os.path.normcase(entry.get("filepath") or "")
        if key and key in found and not entry.get("disabled"):
            entry["_unused"] = found[key]
            if key not in seen:
                seen.add(key)
                marked.append(entry)
        else:
            entry.pop("_unused", None)
    return marked


def all_cached(entries: Iterable[Dict]) -> bool:
    """Метаданные всех включённых jar уже прочитаны — пересчёт быстрый, его можно делать в окне сразу."""
    for entry in entries:
        path = entry.get("filepath")
        if not path or entry.get("disabled") or not str(path).lower().endswith(".jar"):
            continue
        try:
            stat = os.stat(path)
        except OSError:
            continue
        if (os.path.normcase(path), stat.st_size, stat.st_mtime) not in _CACHE:
            return False
    return True


def mark_unused(entries: Iterable[Dict]) -> List[Dict]:
    entries = list(entries)
    return apply_marks(entries, unused_files(entries))
