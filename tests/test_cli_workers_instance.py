"""Консольный режим, фоновые потоки и защита «одна копия программы» (без сети)."""
import os
import time

import pytest

import cli
from enums import ModStatus


# --- Консольный режим ---

@pytest.fixture
def cli_env(tmp_path, monkeypatch):
    """Конфиг и папка игры во временной папке; сканирование — подставное (без сети)."""
    import config as app_config
    game = tmp_path / "server"
    (game / "mods").mkdir(parents=True)
    (game / "mods" / "old.jar").write_bytes(b"old")
    cfg = app_config._normalize({"current_profile": "Сервер", "profiles": {
        "Сервер": {**app_config.default_profile(), "mods_path": str(game), "game_version": "26.4", "loader": "fabric",
                   "manual_mode": True}}})
    monkeypatch.setattr(app_config, "load_config", lambda *a, **k: cfg)
    monkeypatch.setattr(app_config, "CACHE_FILE", str(tmp_path / "cache.db"))
    data = [
        {"name": "Lithium", "project_id": "L", "filepath": str(game / "mods" / "old.jar"), "current_version": "0.1",
         "new_version": "0.2", "download_url": "https://cdn.modrinth.com/l.jar", "status": ModStatus.UPDATE_AVAILABLE},
        {"name": "AppleSkin", "project_id": "A", "filepath": str(game / "mods" / "apple.jar"),
         "status": ModStatus.WRONG_GAME, "wrong_game": "сделан для Minecraft 1.21.11 — версии для 26.4 пока нет"},
    ]
    monkeypatch.setattr("scanner.scan_mods", lambda *a, **k: data)
    printed = []
    monkeypatch.setattr(cli, "_print", lambda msg="": printed.append(str(msg)))
    return printed


def test_cli_list_profiles(cli_env):
    assert cli.run(["--list-profiles"]) == cli.EXIT_OK
    assert any("Сервер" in line and "26.4" in line for line in cli_env)


def test_cli_check_reports_updates_and_problems(cli_env):
    assert cli.run(["--check"]) == cli.EXIT_OK  # Без --fail-on-problems проблемы не меняют код выхода
    text = "\n".join(cli_env)
    assert "Lithium: 0.1 -> 0.2" in text
    assert "Проблемы: 1" in text and "AppleSkin: сделан для Minecraft 1.21.11" in text


def test_cli_fail_on_problems_and_usage_errors(cli_env):
    assert cli.run(["--check", "--fail-on-problems"]) == cli.EXIT_PROBLEMS
    assert cli.run(["--check", "--profile", "Нет такого"]) == cli.EXIT_USAGE
    assert cli.run(["--check", "--game-dir", "C:/нет/такой/папки"]) == cli.EXIT_USAGE


def test_cli_rollback_without_history(cli_env):
    assert cli.run(["--rollback"]) == cli.EXIT_OK
    assert any("Нет операций" in line for line in cli_env)


# --- Фоновые потоки ---

@pytest.fixture(scope="module")
def qapp():
    os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
    from PyQt6.QtCore import QCoreApplication
    return QCoreApplication.instance() or QCoreApplication([])


def _wait(qapp, condition, timeout=5.0):
    end = time.monotonic() + timeout
    while not condition() and time.monotonic() < end:
        qapp.processEvents()
        time.sleep(0.01)
    qapp.processEvents()
    return condition()


def test_task_worker_success_and_failure(qapp):
    from workers import TaskWorker
    results, errors = [], []
    ok = TaskWorker(lambda a, b: a + b, 2, 3)
    ok.succeeded.connect(results.append)
    bad = TaskWorker(lambda: 1 / 0)
    bad.failed.connect(errors.append)
    ok.start()
    bad.start()
    assert _wait(qapp, lambda: results and errors)
    assert results == [5] and "division" in errors[0]


def test_safe_thread_keeps_reference_until_finished(qapp):
    """Окно «забывает» поток сразу после результата — поток не должен уничтожиться, пока run() не вышел."""
    import workers
    done = []
    worker = workers.TaskWorker(lambda: time.sleep(0.2) or "готово")
    worker.succeeded.connect(done.append)
    worker.start()
    assert worker in workers._RUNNING
    worker = None  # Как в окне: ссылка на поток пропала
    assert _wait(qapp, lambda: done and not workers._RUNNING)
    assert done == ["готово"]


def test_update_worker_cancel_and_results(qapp, tmp_path, monkeypatch):
    import workers
    calls = []

    def fake_install(mod, mods_path, transaction, callback, cancelled):
        calls.append(mod["name"])
        callback(10, 10)
        return ModStatus.UPDATED

    monkeypatch.setattr(workers, "install_mod", fake_install)
    worker = workers.UpdateWorker([{"name": "A"}, {"name": "B"}], str(tmp_path), max_workers=2)
    statuses = []
    worker.progress.connect(lambda i, status: statuses.append((i, status)))
    finished = []
    worker.finished.connect(lambda: finished.append(True))
    worker.start()
    assert _wait(qapp, lambda: finished)
    assert sorted(calls) == ["A", "B"] and worker.results == {0: ModStatus.UPDATED, 1: ModStatus.UPDATED}

    stopped = workers.UpdateWorker([{"name": "C"}], str(tmp_path))
    stopped.stop()  # Отменили до начала — мод не ставится
    done = []
    stopped.finished.connect(lambda: done.append(True))
    stopped.start()
    assert _wait(qapp, lambda: done)
    assert stopped.results == {0: ModStatus.CANCELLED} and "C" not in calls


# --- Одна копия программы ---

def test_single_instance_args_and_restart_command(monkeypatch):
    import single_instance
    argv = ["ModUpdater.exe", "D:/pack.mrpack", "--tray", "modupdater://install/abc", "notes.txt"]
    assert single_instance.external_args(argv) == ["D:/pack.mrpack", "modupdater://install/abc"]
    started = []
    monkeypatch.setattr(single_instance.subprocess, "Popen", lambda command, **kw: started.append((command, kw)))
    single_instance.launch_new_instance(["--tray", single_instance.RESTART_FLAG], executable="C:/app/ModUpdater.exe")
    command, kwargs = started[0]
    assert command == ["C:/app/ModUpdater.exe", "--tray", single_instance.RESTART_FLAG]  # Флаг перезапуска — один раз
    assert kwargs["env"]["PYINSTALLER_RESET_ENVIRONMENT"] == "1"


def test_second_copy_hands_arguments_to_first(qapp, monkeypatch):
    """Вторая копия передаёт аргументы первой по локальному каналу; пустое подключение — не команда."""
    import single_instance
    monkeypatch.setattr(single_instance, "SERVER_NAME", f"ModUpdaterTest-{os.getpid()}-{time.monotonic_ns()}")
    assert not single_instance.is_running()
    server = single_instance.InstanceServer()
    received = []
    server.received.connect(received.append)
    try:
        assert single_instance.is_running()
        assert _wait(qapp, lambda: True, 0.2) and received == []  # Проверка «открыта ли» — не команда
        # Вторая копия — отдельный процесс, как в жизни (двойной щелчок по .mrpack при открытой программе)
        import subprocess
        import sys
        project = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        code = ("import sys; sys.path.insert(0, sys.argv[1]); import single_instance as s; "
                "s.SERVER_NAME = sys.argv[2]; sys.exit(0 if s.send_to_running(['D:/pack.mrpack'], 3000) else 1)")
        second = subprocess.Popen([sys.executable, "-c", code, project, single_instance.SERVER_NAME])
        assert _wait(qapp, lambda: received and second.poll() is not None, 15)
        assert second.returncode == 0 and received == [["D:/pack.mrpack"]]
    finally:
        server.server.close()
    assert not single_instance.is_running()
