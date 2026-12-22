"""Моды не для этой версии игры и лишние библиотеки (без сети)."""
import io
import json
import zipfile

import scanner
import unused_mods
from enums import ModStatus
from view_model import build_view_items, is_problem


# --- Не для этой версии игры ---

def test_wrong_game_reason():
    info = {"game_versions": ["1.21.10", "1.21.11"], "loaders": ["fabric"]}
    assert "26.4" in scanner.wrong_game_reason(info, "26.4", "fabric")
    assert scanner.wrong_game_reason(info, "1.21.11", "fabric") is None
    assert scanner.wrong_game_reason(info, "1.21.11", "quilt") is None          # Quilt запускает моды Fabric
    assert "neoforge" in scanner.wrong_game_reason(info, "1.21.11", "neoforge")
    forge = {"game_versions": ["1.20.1"], "loaders": ["forge"]}
    assert scanner.wrong_game_reason(forge, "1.20.1", "neoforge") is None       # NeoForge 1.20.1 = Forge
    assert scanner.wrong_game_reason({"game_versions": []}, "26.4", "fabric") is None  # Сведений нет — не судим
    assert scanner.wrong_game_reason(None, "26.4", "fabric") is None


def test_hotfix_versions_fit():
    """В сборке 26.4.1 подходят моды, отмеченные только 26.4 (на Modrinth — «26.4.x»); в старой нумерации — нет."""
    from game_compat import compatible_game_versions, fits_game
    assert compatible_game_versions("26.4.1") == ["26.4.1", "26.4"]
    assert compatible_game_versions("26.4.3") == ["26.4.3", "26.4.2", "26.4.1", "26.4"]
    assert compatible_game_versions("26.4") == ["26.4"]                 # Мод под исправление может его требовать
    assert compatible_game_versions("1.21.11") == ["1.21.11"]           # 1.21.x — разные обновления игры
    assert compatible_game_versions("26.5-snapshot-1") == ["26.5-snapshot-1"]
    assert compatible_game_versions("") == []
    assert fits_game("26.4.1", ["26.4"]) and not fits_game("26.4", ["26.4.1"])
    assert not fits_game("1.21.11", ["1.21.10"]) and fits_game("", ["1.21"])
    scribble = {"game_versions": ["26.4"], "loaders": ["fabric"]}
    assert scanner.wrong_game_reason(scribble, "26.4.1", "fabric") is None
    assert "26.4.1" in scanner.wrong_game_reason({"game_versions": ["26.3"], "loaders": ["fabric"]}, "26.4.1", "fabric")


def test_mark_wrong_game_only_up_to_date():
    old = {"name": "AppleSkin", "filepath": "a.jar", "status": ModStatus.UP_TO_DATE,
           "installed_info": {"game_versions": ["1.21.11"], "loaders": ["fabric"]}}
    updatable = {"name": "Sodium", "filepath": "s.jar", "status": ModStatus.UPDATE_AVAILABLE,
                 "installed_info": {"game_versions": ["1.21.11"], "loaders": ["fabric"]}}
    fine = {"name": "Lithium", "filepath": "l.jar", "status": ModStatus.UP_TO_DATE,
            "installed_info": {"game_versions": ["26.4"], "loaders": ["fabric"]}}
    scanner.mark_wrong_game([old, updatable, fine], "26.4", "fabric")
    assert old["status"] == ModStatus.WRONG_GAME and "1.21.11" in old["wrong_game"]
    assert updatable["status"] == ModStatus.UPDATE_AVAILABLE and fine["status"] == ModStatus.UP_TO_DATE
    items = build_view_items([old, fine])
    assert is_problem(items[0]) and not is_problem(items[1])  # В карточку «Проблемы»


# --- Лишние библиотеки ---

def _jar(path, fabric=None, toml=None, nested=None):
    with zipfile.ZipFile(path, "w") as z:
        if fabric is not None:
            if nested:
                fabric = {**fabric, "jars": [{"file": f"META-INF/jars/{n}.jar"} for n in nested]}
                for name, meta in nested.items():
                    buffer = io.BytesIO()
                    with zipfile.ZipFile(buffer, "w") as inner:
                        inner.writestr("fabric.mod.json", json.dumps(meta))
                    z.writestr(f"META-INF/jars/{name}.jar", buffer.getvalue())
            z.writestr("fabric.mod.json", json.dumps(fabric))
        if toml is not None:
            z.writestr("META-INF/neoforge.mods.toml", toml)
    return str(path)


def _entry(name, path, **extra):
    return {"name": name, "filepath": path, **extra}


def test_unused_libraries(tmp_path):
    fapi = _jar(tmp_path / "fabric-api.jar", {"id": "fabric-api"},
                nested={"base": {"id": "fabric-api-base"}, "events": {"id": "fabric-events-v1"}})
    cloth = _jar(tmp_path / "cloth.jar", {"id": "cloth-config"})
    yacl = _jar(tmp_path / "yacl.jar", {"id": "yet_another_config_lib_v3"})
    catlib = _jar(tmp_path / "catlib.jar", {"id": "somelib"})                     # Библиотека по каталогу
    hud = _jar(tmp_path / "hud.jar", {"id": "simplehud", "depends": {"fabric-events-v1": "*"}},
               nested={"cloth": {"id": "cloth-config"}})                         # Cloth Config внутри — не библиотека
    user = _jar(tmp_path / "user.jar", {"id": "coolmod", "depends": {"cloth-config": "*", "minecraft": "1.21"}})
    entries = [_entry("Fabric API", fapi), _entry("Cloth Config", cloth), _entry("YACL", yacl),
               _entry("Some Lib", catlib, categories=["library"], project_id="LIB"),
               _entry("Simple HUD", hud), _entry("Cool Mod", user)]
    culling = _jar(tmp_path / "culling.jar", {"id": "moreculling"})  # library + optimization — полезный мод
    entries.append(_entry("More Culling", culling, categories=["library", "optimization", "utility"]))
    names = sorted(u.entry["name"] for u in unused_mods.find_unused(entries))
    assert names == ["Some Lib", "YACL"]  # Fabric API нужен через модуль, Cloth Config — Cool Mod
    # Зависимость из каталога тоже считается использованием
    entries[5]["dependencies"] = [{"project_id": "LIB", "type": "required"}]
    assert [u.entry["name"] for u in unused_mods.find_unused(entries)] == ["YACL"]
    # Выключенный мод не «использует» библиотеку
    entries[5]["disabled"] = True
    assert "Cloth Config" in [u.entry["name"] for u in unused_mods.find_unused(entries)]


def test_unused_marks_and_neoforge(tmp_path):
    lib = _jar(tmp_path / "balm.jar", toml='[[mods]]\nmodId="balm"\n')
    mod = _jar(tmp_path / "waystones.jar", toml='[[mods]]\nmodId="waystones"\n[[dependencies.waystones]]\nmodId="balm"\n'
                                                'type="required"\n[[dependencies.waystones]]\nmodId="neoforge"\n')
    alone = _jar(tmp_path / "kotlin.jar", toml='[[mods]]\nmodId="kotlinforforge"\n')
    broken = tmp_path / "broken.jar"
    broken.write_bytes(b"not a zip")
    top = _entry("Kotlin", alone)
    as_dep = _entry("Kotlin", alone)  # Та же библиотека второй записью (как зависимость) — метим обе
    entries = [_entry("Balm", lib), _entry("Waystones", mod), top, as_dep, _entry("Broken", str(broken),
                                                                                  categories=["library"])]
    marked = unused_mods.mark_unused(entries)
    assert [e["name"] for e in marked] == ["Kotlin"] and top.get("_unused") and as_dep.get("_unused")
    assert not entries[0].get("_unused") and not entries[4].get("_unused")  # Нечитаемый jar не судим
    from query import parse_query
    query = parse_query("is:unused")
    assert [e["name"] for e in entries if query.matches(e, {})] == ["Kotlin", "Kotlin"]


def test_compare_matches_mod_known_only_on_one_side():
    """Мод с CurseForge опознан только в проверенной сборке — в непроверенной он тот же, а не «только слева»."""
    from maintenance import compare_entries
    left = [{"name": "Ping to Map", "project_id": "cf:1551915", "filepath": "/a/mods/ping-to-map-1.1.2.jar",
             "current_version": "1.1.2"},
            {"name": "Sodium", "project_id": "AANobbMI", "filepath": "/a/mods/sodium.jar", "current_version": "0.8"},
            {"name": "Gone", "project_id": "GONE", "filepath": "/a/mods/gone.jar"}]
    right = [{"name": "Ping to Map", "project_id": None, "filepath": "/b/mods/ping-to-map-1.1.2.jar",
              "current_version": "1.1.2"},
             {"name": "Sodium", "project_id": "AANobbMI", "filepath": "/b/mods/sodium.jar.disabled",
              "current_version": "0.8"}]
    diff = compare_entries(left, right)
    assert [e["name"] for e in diff["only_left"]] == ["Gone"] and diff["only_right"] == []
    assert sorted(e["name"] for e in diff["same"]) == ["Ping to Map", "Sodium"]
