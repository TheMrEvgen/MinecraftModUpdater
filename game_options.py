"""
Перенос настроек игры между сборками (без Qt): options.txt — управление, графика, звук и остальное.

options.txt — строки «ключ:значение». Переносятся только выбранные разделы, остальные строки сборки-получателя
остаются как были. Не переносятся: version (версия формата файла — у каждой версии игры своя) и списки
ресурспаков (набор ресурспаков у каждой сборки свой). Перед записью сохраняется копия — перенос можно отменить.
"""
import os
import shutil
from typing import Dict, Iterable, List, Optional, Tuple

from i18n import tr

FILE = "options.txt"
BACKUP_SUFFIX = ".modupdater.bak"

CONTROLS, GRAPHICS, SOUND, OTHER = "controls", "graphics", "sound", "other"
CATEGORY_TITLES = {CONTROLS: tr("Управление (клавиши, мышь)"), GRAPHICS: tr("Графика и экран"),
                   SOUND: tr("Звук"), OTHER: tr("Остальное (язык, чат, доступность…)")}
NEVER = {"version", "resourcePacks", "incompatibleResourcePacks"}  # Своё у каждой сборки
CONTROL_KEYS = {"mouseSensitivity", "invertYMouse", "autoJump", "toggleCrouch", "toggleSprint", "rawMouseInput",
                "discrete_mouse_scroll", "mouseWheelSensitivity", "touchscreen", "operatorItemsTab"}
GRAPHICS_KEYS = {
    "renderDistance", "simulationDistance", "graphicsMode", "guiScale", "maxFps", "fov", "enableVsync", "gamma",
    "ao", "entityShadows", "particles", "mipmapLevels", "biomeBlendRadius", "renderClouds", "cloudRange",
    "fullscreen", "fullscreenResolution", "entityDistanceScaling", "fovEffectScale", "screenEffectScale",
    "darknessEffectScale", "prioritizeChunkUpdates", "menuBackgroundBlurriness", "textureFiltering", "bobView",
    "glintSpeed", "glintStrength", "damageTiltStrength", "attackIndicator", "showAutosaveIndicator",
    "inactivityFpsLimit", "maxAnisotropyBit", "chunkSectionFadeInTime", "improvedTransparency", "vignette",
}


def category_of(key: str) -> Optional[str]:
    if key in NEVER:
        return None
    if key.startswith("key_") or key in CONTROL_KEYS:
        return CONTROLS
    if key.startswith("soundCategory_") or key in ("soundDevice", "showSubtitles", "directionalAudio"):
        return SOUND
    if key in GRAPHICS_KEYS:
        return GRAPHICS
    return OTHER


def path_of(game_dir: str) -> str:
    return os.path.join(game_dir, FILE)


def read_options(path: str) -> List[Tuple[str, str]]:
    """Строки options.txt как (ключ, значение) — в исходном порядке. Нет файла — пусто."""
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        return []
    result = []
    for line in lines:
        if ":" in line:
            key, value = line.split(":", 1)
            result.append((key, value))
    return result


def available(game_dir: str) -> Dict[str, int]:
    """Сколько настроек каждого раздела есть в сборке (для окна выбора)."""
    counts: Dict[str, int] = {}
    for key, _ in read_options(path_of(game_dir)):
        category = category_of(key)
        if category:
            counts[category] = counts.get(category, 0) + 1
    return counts


def transfer(source_dir: str, target_dir: str, categories: Iterable[str]) -> Tuple[int, Optional[str]]:
    """
    Переносит выбранные разделы настроек из одной сборки в другую. Возвращает (сколько строк изменено или
    добавлено, путь копии прежнего options.txt — для отмены; None, если файла не было).
    """
    wanted = set(categories)
    source = [(k, v) for k, v in read_options(path_of(source_dir)) if category_of(k) in wanted]
    if not source:
        raise ValueError(tr("В сборке-источнике нет таких настроек — запустите её хотя бы раз."))
    target_path = path_of(target_dir)
    target = read_options(target_path)
    values = dict(source)
    changed = 0
    merged = []
    for key, value in target:
        if key in values:
            if values[key] != value:
                changed += 1
            merged.append((key, values.pop(key)))
        else:
            merged.append((key, value))
    if not target:  # У сборки ещё нет настроек: версия формата — как у источника, иначе игра их не поймёт
        merged += [(k, v) for k, v in read_options(path_of(source_dir)) if k == "version"]
    for key, value in source:
        if key in values:  # Ключа у получателя не было (например, клавиша мода)
            merged.append((key, value))
            changed += 1
    backup = None
    if os.path.isfile(target_path):
        backup = target_path + BACKUP_SUFFIX
        shutil.copy2(target_path, backup)
    os.makedirs(target_dir, exist_ok=True)
    with open(target_path + ".tmp", "w", encoding="utf-8", newline="\n") as f:
        f.write("".join(f"{k}:{v}\n" for k, v in merged))
    os.replace(target_path + ".tmp", target_path)
    return changed, backup


def undo(target_dir: str, backup: Optional[str]):
    """Возвращает options.txt как было до переноса (backup None — файла не было, удаляем перенесённый)."""
    target_path = path_of(target_dir)
    if backup and os.path.isfile(backup):
        shutil.copy2(backup, target_path)
    elif not backup and os.path.isfile(target_path):
        os.remove(target_path)
