"""Ожидание версий, состав обновления сборки, перенос настроек игры, «Ускорить сборку», сервер из сборки (без сети)."""
import hashlib
import json
import os
import zipfile

import game_options
import manual_files
import modpack_install
import modpack_server
import speedup
from enums import ModStatus
from view_model import track_waiting


# --- Ждать версию для новой игры ---

def test_track_waiting():
    apple = {"name": "AppleSkin", "project_id": "A", "filepath": "a.jar", "status": ModStatus.WRONG_GAME}
    armor = {"name": "Armor", "project_id": "B", "filepath": "b.jar", "status": ModStatus.WRONG_GAME}
    waiting, arrived = track_waiting({}, [apple, armor], "26.4")
    assert set(waiting) == {"A", "B"} and arrived == []
    apple["status"] = ModStatus.UPDATE_AVAILABLE  # Вышла версия для 26.4
    waiting, arrived = track_waiting(waiting, [apple, armor], "26.4")
    assert arrived == ["AppleSkin"] and set(waiting) == {"B"}
    waiting, arrived = track_waiting(waiting, [apple], "26.4")  # Armor убрали из сборки — забыли
    assert waiting == {} and arrived == []
    waiting, _ = track_waiting({"B": {"name": "Armor", "game": "1.21.11"}}, [armor], "26.4")
    assert waiting == {"B": {"name": "Armor", "game": "26.4"}}  # Ждём уже для новой версии игры


# --- Состав обновления сборки ---

def test_describe_update():
    item = modpack_install.PackFile
    update = modpack_install.UpdatePlan(
        download=[item("mods/sodium-fabric-0.6.13+mc1.21.1.jar", "u"), item("mods/new-mod-1.0.jar", "u", name="New Mod"),
                  item("mods/same-1.0.jar", "u")],
        remove=["mods/sodium-fabric-0.6.12+mc1.21.1.jar", "mods/gone-2.0.jar.disabled"],
        overrides=[], kept=[], user_mods=[], replaced=["mods/same-1.0.jar"])
    diff = modpack_install.describe_update(update)
    updated = dict(diff["updated"])
    assert updated["sodium-fabric-0.6.12+mc1.21.1.jar"] == "sodium-fabric-0.6.13+mc1.21.1.jar"
    assert "same-1.0.jar" in updated  # Тот же файл, но другой в новой версии
    assert diff["added"] == ["New Mod"] and diff["removed"] == ["gone-2.0.jar.disabled"]


# --- Перенос настроек игры ---

def test_game_options_transfer(tmp_path):
    source, target = tmp_path / "a", tmp_path / "b"
    source.mkdir()
    target.mkdir()
    (source / "options.txt").write_text("version:4400\nkey_key.jump:key.keyboard.space\nsoundCategory_music:0.0\n"
                                        "renderDistance:16\nlang:ru_ru\nresourcePacks:[\"vanilla\"]\n"
                                        "key_key.mymod.open:key.keyboard.m\n", encoding="utf-8")
    (target / "options.txt").write_text("version:3955\nkey_key.jump:key.keyboard.w\nrenderDistance:8\n"
                                        "resourcePacks:[\"file/pack.zip\"]\n", encoding="utf-8")
    assert game_options.available(str(source)) == {"controls": 2, "sound": 1, "graphics": 1, "other": 1}
    changed, backup = game_options.transfer(str(source), str(target), [game_options.CONTROLS, game_options.SOUND])
    text = (target / "options.txt").read_text(encoding="utf-8")
    assert changed == 3 and "key_key.jump:key.keyboard.space" in text and "key_key.mymod.open" in text
    assert "version:3955" in text and "renderDistance:8" in text and "lang" not in text  # Не выбранное — не трогаем
    assert 'resourcePacks:["file/pack.zip"]' in text
    game_options.undo(str(target), backup)
    assert "key.keyboard.w" in (target / "options.txt").read_text(encoding="utf-8")
    fresh = tmp_path / "fresh"
    game_options.transfer(str(source), str(fresh), [game_options.GRAPHICS])
    assert (fresh / "options.txt").read_text(encoding="utf-8").splitlines() == ["version:4400", "renderDistance:16"]


# --- Ускорить сборку ---

class FakeModrinth:
    def __init__(self, without_version=()):
        self.without = set(without_version)

    def get(self, url, params=None, timeout=None):
        if url.endswith("/projects"):
            slugs = json.loads(params["ids"])
            data = [{"id": s.upper(), "slug": s, "title": s.title()} for s in slugs]
        else:
            pid = url.split("/project/")[1].split("/")[0]
            data = [] if pid.lower() in self.without else [{"id": "v"}]

        class Response:
            def raise_for_status(self):
                pass

            def json(self):
                return data
        return Response()


def test_speedup_candidates():
    entries = [{"name": "Lithium", "slug": "lithium", "filepath": "l.jar"},
               {"name": "OptiFabric", "filepath": "optifabric.jar"},            # Конфликтует с Sodium
               {"name": "FerriteCore", "filepath": "f.jar", "disabled": True}]  # Выключен — предлагаем
    found = [c["slug"] for c in speedup.candidates("26.4", "fabric", entries, FakeModrinth(without_version={"ebe"}))]
    assert "lithium" not in found and "sodium" not in found and "ebe" not in found
    assert "ferrite-core" in found and "dynamic-fps" in found
    forge = [c["slug"] for c in speedup.candidates("1.20.1", "forge", [], FakeModrinth())]
    assert "embeddium" in forge and "sodium" not in forge
    assert speedup.candidates("26.4", "vanilla", [], FakeModrinth()) == []


# --- Сервер из сборки ---

def test_server_from_mrpack(tmp_path, monkeypatch):
    server_mod, client_mod, server_only = b"lithium", b"dynamic-fps", b"server-only"
    files = [
        {"path": "mods/lithium.jar", "downloads": ["https://cdn.modrinth.com/l.jar"],
         "hashes": {"sha1": hashlib.sha1(server_mod).hexdigest()}, "env": {"client": "required", "server": "required"}},
        {"path": "mods/dynamic-fps.jar", "downloads": ["https://cdn.modrinth.com/d.jar"],     # Автор пометил required,
         "hashes": {"sha1": hashlib.sha1(client_mod).hexdigest()}, "env": {"server": "required"}},  # но на Modrinth — клиент
        {"path": "mods/menu.jar", "downloads": ["https://cdn.modrinth.com/m.jar"], "hashes": {},
         "env": {"server": "unsupported"}},
        {"path": "mods/server-only.jar", "downloads": ["https://cdn.modrinth.com/s.jar"],
         "hashes": {"sha1": hashlib.sha1(server_only).hexdigest()}, "env": {"client": "unsupported"}},
    ]
    archive = tmp_path / "pack.mrpack"
    with zipfile.ZipFile(archive, "w") as z:
        z.writestr("modrinth.index.json", json.dumps({
            "formatVersion": 1, "game": "minecraft", "versionId": "1", "name": "Пак",
            "dependencies": {"minecraft": "26.4", "fabric-loader": "0.20.1"}, "files": files}))
        z.writestr("overrides/config/a.toml", "a=1")
        z.writestr("client-overrides/options.txt", "fov:90")
        z.writestr("server-overrides/server.properties", "motd=Пак")
    plan = modpack_install.load_plan(str(archive))
    contents = {"https://cdn.modrinth.com/l.jar": server_mod, "https://cdn.modrinth.com/d.jar": client_mod,
                "https://cdn.modrinth.com/s.jar": server_only}
    client_sha = hashlib.sha1(client_mod).hexdigest()

    class Session:
        def get(self, url, params=None, timeout=None, stream=False, headers=None):
            class Response:
                status_code, headers = 200, {}
                content = contents.get(url, b"")

                def raise_for_status(self):
                    pass

                def json(self):
                    return [{"id": "DFPS", "server_side": "unsupported"}]
            return Response()

        def post(self, url, json=None, timeout=None):
            class Response:
                def raise_for_status(self):
                    pass

                def json(self):
                    return {client_sha: {"project_id": "DFPS"}}
            return Response()

    import server_pack
    monkeypatch.setattr(server_pack, "_fabric_server", lambda folder, *a: open(f"{folder}/start.bat", "w").close()
                        or "start.bat")
    folder = tmp_path / "server"
    result = modpack_server.build(plan, "proj", str(folder), session=Session())
    assert sorted(os.listdir(folder / "mods")) == ["lithium.jar", "server-only.jar"]
    assert result.mods == 2 and set(result.client_only) == {"dynamic-fps.jar", "menu.jar"}
    assert (folder / "config" / "a.toml").exists() and (folder / "server.properties").exists()
    assert not (folder / "options.txt").exists() and (folder / "start.bat").exists()
    assert (folder / "README_SERVER.txt").exists() and not result.errors
    try:
        modpack_server.build(plan, "proj", str(folder), session=Session())
        assert False, "в непустую папку сервер не собирается"
    except ValueError:
        pass


# --- Папка «Загрузки» и кэш контрольных сумм ---

def test_downloads_folder_and_hash_cache(tmp_path, monkeypatch):
    assert os.path.isdir(modpack_install.downloads_folder())
    file = tmp_path / "mod.jar"
    file.write_bytes(b"other")
    calls = []
    real = modpack_install._check_hash
    monkeypatch.setattr(modpack_install, "_check_hash", lambda p, h: calls.append(p) or real(p, h))
    wanted = {"sha1": hashlib.sha1(b"mod").hexdigest()}
    assert not manual_files._hash_ok(str(file), wanted) and not manual_files._hash_ok(str(file), wanted)
    assert len(calls) == 1  # Тот же файл — сумма не пересчитывается каждые 2 секунды
    file.write_bytes(b"mod")
    os.utime(file, (1, 1))
    assert manual_files._hash_ok(str(file), wanted) and len(calls) == 2  # Файл изменился — проверили заново
