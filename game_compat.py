"""
Какие версии Minecraft подходят друг другу.

С 2026 года Minecraft нумеруется «год.выпуск.исправление»: 26.4, 26.4.1, 26.4.2. Исправление не меняет того,
на что опираются моды, и авторы часто отмечают сборку мода только «26.4» (на Modrinth это видно как «26.4.x»).
Поэтому в сборке 26.4.1 подходят моды для 26.4.1 и для 26.4, а в сборке 26.4 — только для 26.4: мод,
собранный под исправление, может требовать именно его.

В старой нумерации (1.21.4, 1.21.5…) третья цифра — полноценное обновление, моды между ними часто ломаются,
поэтому там нужна точная версия.
"""
import re
from typing import Iterable, List, Optional

_NEW_SCHEME = re.compile(r"^(\d+)\.(\d+)(?:\.(\d+))?$")


def compatible_game_versions(game_version: Optional[str]) -> List[str]:
    """Версии игры, моды для которых подходят сборке: сама версия первой, затем прежние исправления того же выпуска."""
    if not game_version:
        return []
    match = _NEW_SCHEME.match(game_version)
    if not match or match.group(1) == "1":
        return [game_version]
    base = f"{match.group(1)}.{match.group(2)}"
    fix = int(match.group(3) or 0)
    return [game_version] + [f"{base}.{i}" for i in range(fix - 1, 0, -1)] + ([base] if fix else [])


def fits_game(game_version: Optional[str], versions: Iterable[str]) -> bool:
    """Подходит ли сборке файл, отмеченный версиями игры versions. Без версии сборки — подходит любой."""
    if not game_version:
        return True
    allowed = {v.lower() for v in compatible_game_versions(game_version)}
    return any(str(v).lower() in allowed for v in versions or [])
