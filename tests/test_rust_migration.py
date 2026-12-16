"""Переход на версию на Rust: кому предлагаем, когда напоминаем, замена .exe с копией прежней версии (без сети)."""
import os

import rust_migration
import self_update


def release(tag, prerelease=False, draft=False, assets=(rust_migration.EXE_ASSET, rust_migration.CHECKSUM_ASSET)):
    return {"tag_name": tag, "prerelease": prerelease, "draft": draft, "body": f"notes {tag}",
            "html_url": f"https://example.com/{tag}",
            "assets": [{"name": name, "browser_download_url": f"https://example.com/{tag}/{name}", "size": 12_000_000}
                       for name in assets]}


def test_who_gets_the_offer():
    alpha = release("rust-v4.0.0-alpha.3", prerelease=True)
    beta = release("rust-v4.0.0-beta.1", prerelease=True)
    stable = release("rust-v4.0.0")
    python = release("v3.9.0-beta", prerelease=True, assets=(self_update.EXE_ASSET, self_update.CHECKSUM_ASSET))
    # alpha — никому, даже бета-пользователям
    assert rust_migration.pick_release([alpha, python], "3.9.0-beta") is None
    # beta — только тем, у кого бета Python-версии
    assert rust_migration.pick_release([alpha, beta], "3.9.0-beta").version == "4.0.0-beta.1"
    assert rust_migration.pick_release([alpha, beta], "3.8.0") is None
    # стабильная — всем, и она новее беты
    assert rust_migration.pick_release([beta, stable], "3.8.0").version == "4.0.0"
    assert rust_migration.pick_release([beta, stable], "3.9.0-beta").version == "4.0.0"
    # без нужных файлов и черновики — мимо
    assert rust_migration.pick_release([release("rust-v4.0.0", assets=("ModUpdater-alpha.exe",))], "3.8.0") is None
    assert rust_migration.pick_release([release("rust-v4.0.0", draft=True)], "3.8.0") is None


def test_python_update_ignores_rust_releases():
    """Обычное обновление Python-версии не должно предложить Rust-выпуск."""
    rust = release("rust-v4.0.0")
    assert self_update.pick_release([rust], "3.9.0-beta", allow_prerelease=True) is None


def test_remind_rules():
    found = rust_migration.pick_release([release("rust-v4.0.0")], "3.8.0")
    assert rust_migration.should_offer(found, {}, now=1_000_000)
    assert not rust_migration.should_offer(found, {"rust_offer_skip": "4.0.0"}, now=1_000_000)
    assert rust_migration.should_offer(found, {"rust_offer_skip": "4.0.0-beta.1"}, now=1_000_000)  # Отказались от беты
    assert not rust_migration.should_offer(found, {"rust_offer_later": 1_000_000 - 3600}, now=1_000_000)
    assert rust_migration.should_offer(found, {"rust_offer_later": 1_000_000 - 4 * 24 * 3600}, now=1_000_000)
    assert not rust_migration.should_offer(None, {})
    assert rust_migration.needs_check({}, now=1_000_000)
    assert not rust_migration.needs_check({"rust_offer_last_check": 1_000_000 - 60}, now=1_000_000)


def test_migrate_keeps_python_copy(tmp_path):
    install = tmp_path / "Programs"
    install.mkdir()
    current = install / "ModUpdater.exe"
    current.write_bytes(b"python")
    new = tmp_path / "updates" / "ModUpdater-4.0.0.exe"
    new.parent.mkdir()
    new.write_bytes(b"rust")
    data = tmp_path / "data"
    (data / "alpha").mkdir(parents=True)
    (data / "alpha" / "config.json").write_text("{}", encoding="utf-8")

    backup = rust_migration.migrate(str(new), str(current), "3.9.0-beta", data_dir=str(data))

    assert current.read_bytes() == b"rust" and not new.exists()
    assert open(backup, "rb").read() == b"python"
    assert os.path.dirname(backup) == str(data / rust_migration.BACKUP_FOLDER)
    # Прежняя копия настроек alpha отодвинута — новая версия заново перенесёт сборки при первом запуске
    names = os.listdir(data / "alpha")
    assert "config.json" not in names and any(n.startswith("config.before-migration-") for n in names)
