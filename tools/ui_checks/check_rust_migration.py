"""Переход на версию на Rust: окно предложения, «Позже», «Не предлагать», загрузка с проверкой SHA-256,
замена .exe с копией прежней версии, запуск новой. GitHub и скачивание подменены, «текущий .exe» — файл в рабочей папке."""
import hashlib
import logging
import os
import shutil
import sys
import time

PROJECT, SP = sys.argv[1], sys.argv[2]
GAME = f"{SP}/game2"
SHOTS = f"{SP}/shots/rust"
DATA = f"{SP}/rust_migration/data"
sys.path.insert(0, PROJECT)
logging.basicConfig(level=logging.WARNING)
import config as app_config  # noqa: E402

app_config.CACHE_FILE = f"{SP}/cache/mod_cache.db"
app_config.ICON_CACHE_DIR = f"{SP}/cache/icons96"
app_config.load_config = lambda *a, **k: app_config._normalize({
    "theme": "dark", "current_profile": "Сборка",
    "profiles": {"Сборка": {**app_config.default_profile(), "mods_path": GAME, "manual_mode": True,
                            "game_version": "1.21.11", "loader": "fabric"}},
    "settings": {"auto_check": False, "discover_launchers": False, "app_update_check": True}})
app_config.save_config = lambda *a, **k: None
os.makedirs(SHOTS, exist_ok=True)

import rust_migration  # noqa: E402
import self_update  # noqa: E402

PAYLOAD = b"MZ" + os.urandom(3 * 1024 * 1024)
CHECKSUM = hashlib.sha256(PAYLOAD).hexdigest()
EXE = os.path.join(SP, "rust_migration", "Programs", "ModUpdater.exe")
shutil.rmtree(os.path.join(SP, "rust_migration"), ignore_errors=True)
os.makedirs(os.path.dirname(EXE))
os.makedirs(os.path.join(DATA, "alpha"))
with open(EXE, "wb") as f:
    f.write(b"python exe" + b"\0" * (44 * 1024 * 1024))  # Как настоящая Python-сборка — 44 МБ
with open(os.path.join(DATA, "alpha", "config.json"), "w", encoding="utf-8") as f:
    f.write("{}")


class FakeSession:
    def get(self, url, stream=False, **kwargs):
        class Response:
            text = f"{CHECKSUM}  ModUpdater-rs.exe\n"
            headers = {"Content-Length": str(len(PAYLOAD))}

            def raise_for_status(self):
                pass

            def json(self):
                return []

            def iter_content(self, size):
                for i in range(0, len(PAYLOAD), 64 * 1024):
                    time.sleep(0.01)
                    yield PAYLOAD[i:i + 64 * 1024]

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

        return Response()


RELEASE = self_update.Release(
    version="4.0.0-beta.1", tag="rust-v4.0.0-beta.1", page_url="https://example.com/release",
    notes="### Новое\n- Окно на Slint: открывается сразу\n- Файл программы в 4 раза меньше\n\n"
          "### Как и раньше\n- Сборки, каталог, статистика, история и откат",
    exe_url="https://example.com/ModUpdater-rs.exe", checksum_url="https://example.com/ModUpdater-rs.exe.sha256",
    size=12 * 1024 * 1024, prerelease=True)
self_update.SESSION = FakeSession()
self_update.supported = lambda: True
self_update.current_executable = lambda: EXE
self_update.downloads_folder = lambda: os.path.join(SP, "rust_migration", "downloads")
rust_migration.check = lambda *a, **k: RELEASE
launched = []
rust_migration.launch = lambda exe: launched.append(exe)
original_migrate = rust_migration.migrate
rust_migration.migrate = lambda new, cur, ver, data_dir=None: original_migrate(new, cur, ver, data_dir=DATA)
rust_migration.backup_dir = lambda: os.path.join(DATA, rust_migration.BACKUP_FOLDER)

from PyQt6.QtCore import QEventLoop, Qt, QTimer  # noqa: E402
from PyQt6.QtWidgets import QApplication  # noqa: E402
from main import create_app  # noqa: E402

app = create_app()
import main_window as mw  # noqa: E402

w = mw.ModUpdaterApp()
w.setAttribute(Qt.WidgetAttribute.WA_DontShowOnScreen, True)
w.resize(1200, 800)
w.show()
toasts = []
original_show = w.toasts.show
w.toasts.show = lambda text, *a, **k: (toasts.append(text), original_show(text, *a, **k))
closed = []
QApplication.instance().closeAllWindows = lambda: closed.append(True)


def pump(sec=0.3):
    end = time.time() + sec
    while time.time() < end:
        app.processEvents(QEventLoop.ProcessEventsFlag.AllEvents, 30)
        time.sleep(0.01)


def check(label, condition):
    print(("OK   " if condition else "FAIL ") + label, flush=True)


def when_dialog(action):
    def step():
        dialog = QApplication.activeModalWidget()
        if dialog is None or not hasattr(dialog, "go_btn"):
            QTimer.singleShot(100, step)
            return
        action(dialog)
    QTimer.singleShot(200, step)


pump(1)

# 1. «Позже»: окно показано, напоминание откладывается
shots = {}


def later(dialog):
    pump(0.3)
    dialog.grab().save(f"{SHOTS}/01_offer.png")
    shots["size"] = dialog.findChildren(type(dialog.progress_text))
    shots["go"] = dialog.go_btn.text()
    dialog.notes_toggle.click()
    pump(0.2)
    dialog.grab().save(f"{SHOTS}/01b_offer_notes.png")
    dialog.later_btn.click()


when_dialog(later)
w._check_rust_version()
pump(1.5)
check("окно показано и снимок сделан", os.path.exists(f"{SHOTS}/01_offer.png"))
check("«Позже» запомнено", bool(w.settings.get("rust_offer_later")))
texts = [lbl.text() for lbl in shots.get("size", [])]
check(f"размеры в окне: в 4 раза меньше, 12 МБ вместо 44 МБ — {[t for t in texts if 'МБ' in t or 'раза' in t][:2]}",
      any(t == "12 МБ вместо 44 МБ" for t in texts) and any(t == "В 4 раза меньше" for t in texts))
check(f"бета — приглашение в тестирование: «{shots.get('go')}»", shots.get("go") == "Попробовать бету")

# 1b. Стабильный выпуск — «Перейти»; крестик — то же, что «Не сейчас»
from ui.rust_offer import RustMigrationDialog  # noqa: E402

stable = self_update.Release(**{**RELEASE.__dict__, "version": "4.0.0", "tag": "rust-v4.0.0", "prerelease": False})
light = RustMigrationDialog(w, w.tokens, stable, app_config.APP_VERSION,
                            44 * 1024 * 1024, True, "C:/Users/me/AppData/Local/MinecraftModUpdater/python_version")
light.setAttribute(Qt.WidgetAttribute.WA_DontShowOnScreen, True)
light.show()
pump(0.3)
light.grab().save(f"{SHOTS}/03_offer_stable.png")
check(f"стабильная — «{light.go_btn.text()}»", light.go_btn.text() == "Перейти на новую версию")
light.hero.close_btn.click()
check("крестик — «Не сейчас»", light.later and not light.skipped)

# 2. Сразу после «Позже» повторная проверка окно не показывает
w.settings["rust_offer_last_check"] = 0
w._check_rust_version()
pump(1)
check("после «Позже» окно не всплывает", QApplication.activeModalWidget() is None)

# 3. «Не предлагать»
w.settings["rust_offer_later"] = 0
w.settings["rust_offer_last_check"] = 0
when_dialog(lambda d: d.skip_btn.click())
w._check_rust_version()
pump(1.5)
check("«Не предлагать» запомнено для 4.0.0-beta.1", w.settings.get("rust_offer_skip") == "4.0.0-beta.1")
check(f"уведомление об отказе: {toasts[-1:]}", any("больше не предлагаем" in t for t in toasts))

# 4. Переход: загрузка, проверка, замена .exe, копия прежней версии, запуск новой
w.settings.pop("rust_offer_skip")
state = {"progress": False}


def go(dialog):
    dialog.go_btn.click()

    def watch():
        if dialog.progress.isVisible() and dialog.progress.value() > 0 and not state["progress"]:
            state["progress"] = True
            dialog.grab().save(f"{SHOTS}/02_downloading.png")
        if dialog.isVisible():
            QTimer.singleShot(50, watch)
    watch()


when_dialog(go)
w._open_rust_migration()
pump(0.5)
check("прогресс загрузки показан", state["progress"])
with open(EXE, "rb") as f:
    check("новая версия на месте ModUpdater.exe", f.read() == PAYLOAD)
backup = os.path.join(DATA, rust_migration.BACKUP_FOLDER, f"ModUpdater-{app_config.APP_VERSION}.exe")
check(f"копия Python-версии сохранена: {os.path.basename(backup)}",
      os.path.exists(backup) and open(backup, "rb").read(10) == b"python exe")
check("прежние настройки alpha отодвинуты", not os.path.exists(os.path.join(DATA, "alpha", "config.json")))
check("новая версия запущена", launched == [EXE])
check("эта версия закрывается (не в трей)", closed == [True] and w._quitting)
print("done")
