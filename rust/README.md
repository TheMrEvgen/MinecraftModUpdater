# Minecraft Mod Updater на Rust (alpha)

Переписанная версия программы. Живёт в ветке `alpha`, Python-версия в `main` продолжает выходить как обычно.
Python-код в этой ветке остаётся как образец, с которого переносится логика. Когда Rust-версия догонит Python-версию,
ветка вольётся в `main`.

## Устройство

```
rust/
  crates/
    mmu-core/   логика без интерфейса: моды, Modrinth, обновления, бэкапы
    mmu-cli/    консольная версия (mmu.exe)
    mmu-gui/    окно на Slint (ModUpdater-alpha.exe), разметка в ui/app.slint
```

Правило: всё, что можно проверить без окна, живёт в `mmu-core` и покрыто тестами. Окно и консоль только вызывают ядро.

## Сборка

Нужны [rustup](https://rustup.rs) и Visual Studio Build Tools с компонентом «Разработка классических приложений на C++».

```
cd rust
cargo test                # тесты
cargo run -p mmu-gui      # окно
cargo run -p mmu-cli -- check "путь к сборке"
cargo build --release     # target/release/ModUpdater-alpha.exe и mmu.exe
```

Консольная версия:

```
mmu detect <папка>                 что определилось: mods, версия игры, загрузчик
mmu check  <папка> [--json]        проверить обновления
mmu update <папка> [--force]       обновить всё (с бэкапом)
mmu rollback <папка>               откатить последнее изменение
```

`<папка>` — папка игры, экземпляра Prism или сама папка mods. Версию игры и загрузчик можно задать `--game-version`
и `--loader`, канал — `--channel release|beta|alpha`. Коды возврата как у Python-версии: 0, 1 (часть не обновилась),
2 (ошибка параметров), 3 (файлы заняты — игра запущена).

Параметры консольного режима Python-версии работают и в `mmu.exe`, и в самой программе (`ModUpdater.exe --check`):

```
ModUpdater.exe --list-profiles
ModUpdater.exe --profile "Моя сборка" --check [--fail-on-problems]
ModUpdater.exe --profile "Моя сборка" --update-all [--no-deps] [--no-snapshot] [--force]
ModUpdater.exe --game-dir "D:\server" --game-version 1.21.1 --loader fabric --update-all
ModUpdater.exe --profile "Моя сборка" --content datapacks --world "Мир" --rollback
```

Коды возврата: 0 — успех, 1 — часть не обновилась, 2 — ошибка параметров, 3 — файлы заняты, 4 — проблемы в сборке
(с `--fail-on-problems`). Полный список — `--help`.

## Совместимость с Python-версией

- Бэкапы и журнал операций в том же формате (`mods/ModUpdater_Backups/transactions/…/manifest.json`):
  изменение, сделанное одной версией, откатывается другой.
- Выпуски alpha нельзя смешивать с выпусками Python-версии:
  - тег выпуска — `rust-v4.0.0-alpha.N`, а не `v…`, иначе запустится сборка Python-версии (`release.yml`);
  - в выпуске exe называется `ModUpdater-rs.exe` (+ `ModUpdater-rs.exe.sha256`), а не `ModUpdater.exe`,
    иначе обычное автообновление 3.x предложит его пользователям.
- Выпуск — тегом `rust-v<версия из Cargo.toml>`; описание берётся из раздела версии в `CHANGELOG.md`.
  Выпуск не помечается «последним» на GitHub — там остаётся Python-версия.

## Переход с Python-версии

Python-версия (с 3.9.x, `rust_migration.py`) сама показывает окно «Mod Updater 4.0 — переписан на Rust»:

| Выпуск | Кому предлагается |
|---|---|
| `rust-v4.0.0-alpha.N` | никому |
| `rust-v4.0.0-beta.N`, `rc.N` | тем, у кого стоит бета Python-версии |
| `rust-v4.0.0` и новее | всем |

Кнопка «Перейти» скачивает `ModUpdater-rs.exe` (с проверкой SHA-256), кладёт копию Python-версии в
`%LOCALAPPDATA%\MinecraftModUpdater\python_version` и ставит Rust-версию на место `ModUpdater.exe` — ярлыки,
«Установка программ» и открытие .mrpack продолжают вести в программу. Бета и стабильная Rust-версия читают
тот же `config.json`, что и Python-версия, поэтому после перехода сборки и настройки на месте. Копию настроек
alpha окно перехода отодвигает в `config.before-migration-*.json` — из неё уже ничего не забирается.

**Перед первым `rust-v4.0.0-beta.1`** (иначе часть пользователей потеряет функции):

- [x] установка готовых сборок .mrpack: из каталога и из файла, в Prism/MultiMC или в папку, докачка не скачавшихся файлов;
- [x] обслуживание сборок Modrinth: обновление (с отменой), проверка и перекачка испорченного, instance.cfg;
- [x] сборки CurseForge (.zip): карты, датапаки, файлы «только с сайта» (тот же файл с Modrinth, похожий на выбор, «Загрузки»);
- [x] CurseForge как источник модов и в каталоге; недостающие и несовместимые зависимости, конфликты версий, дубли из двух каталогов;
- [x] перенос сборки в другой лаунчер, сервер из сборки, экспорт; установка в Minecraft Launcher, Modrinth App и CurseForge App;
- [x] GitHub как источник модов, вид «дерево», кэш;
- [x] аргументы Python-версии: `--uninstall` (удаление из «Установки программ»), ссылки `modupdater://`,
      одна копия программы (повторный запуск передаёт файл или ссылку открытому окну);
- [x] самообновление по выпускам `rust-v*` и удаление `ModUpdater.exe.old`, оставшегося после перехода;
- [x] снимки, разбор краша, поиск виновника, запуск игры с наблюдением (история запусков);
      автоматический поиск (сам запускает игру через Prism/MultiMC), правка Java и памяти в лаунчере из разбора
      и проверка перед «Играть», обновление загрузчика в сборке лаунчера;
- [x] консольный режим Python-версии (`--check`, `--update-all`, `--rollback`, `--list-profiles` и параметры);
- [x] английский язык, трей, автозапуск, фоновая проверка; акцентный цвет и масштаб интерфейса;
- [x] своя папка настроек вместо `alpha`: бета и стабильная работают в общей с Python-версией папке, первый запуск
      забирает из `alpha` сборки и связи с GitHub, которых там нет (alpha-выпуски по-прежнему держат свою копию).
- [x] проверка модов на вирусы (fractureiser, общий с Python-версией кэш), проверка целостности файлов,
      очистка старых бэкапов (вручную и после обновления); клонирование, сравнение сборок, перенос настроек
      игры (options.txt) с отменой; лишние библиотеки (подсказка и `is:unused`);
- [x] экспорт и импорт настроек программы (общий формат с Python-версией); лимиты бэкапов и занятое место
      в «Настройках»; наборы модов; фильтры `is:new`, `is:abandoned`, `is:note`, `is:lib`;
- [x] кнопка «Вернуться на прежнюю версию» (копия Python-версии после перехода);
- [x] «Перейти на другую версию Minecraft» (готовность модов, смена версии в лаунчере), «Ускорить сборку»;
- [ ] «Моды во всех сборках»: поиск мода по сборкам и освобождение места жёсткими ссылками;
- [ ] страница «Загрузки» (скорость, очередь, пауза, повтор), быстрые команды Ctrl+K, горячие клавиши и их настройка,
      «Отменить последнее действие» (Ctrl+Z), мастер первого запуска, режим «Минимум».

## Что уже перенесено

| Python (main) | Rust | Состояние |
|---|---|---|
| `scanner.read_mod_metadata` | `mmu-core::jar` | ✅ Fabric, Quilt, Forge, NeoForge, MANIFEST.MF |
| хеши, проверка файлов | `mmu-core::hash` | ✅ |
| запросы Modrinth | `mmu-core::modrinth` | ✅ по хешам, последние версии, проекты |
| `scanner.scan_mods` | `mmu-core::scan` | ✅ статусы, дубликаты, зависимости, «Не для этой версии», CurseForge, GitHub |
| `ModCache` | `mmu-core::cache` | ✅ SQLite: файлы, отпечатки CurseForge, ответы Modrinth (свой файл `scan_cache.db`) |
| `github_source` | `mmu-core::github` | ✅ выпуски, ETag-кэш, лимит запросов, ручные связи `github_links.json` |
| `view_model` | `mmu-core::view` | ✅ группы, фильтры, метки, виды «Все» / «Только мои» / «Дерево» |
| `updater` (журнал, откат) | `mmu-core::transaction` | ✅ |
| `updater.install_mod` | `mmu-core::install` | ✅ параллельное скачивание, проверка хеша, возврат при сбое |
| `game_detection` | `mmu-core::detect` | ✅ Prism (mmc-pack.json), папка versions |
| `launchers`, `official_launcher`, `modrinth_app` | `mmu-core::launchers`, `official`, `modrinth_app` | ✅ сборки всех лаунчеров, установки и загрузчики, профили Modrinth App |
| `modpack_targets`, перенос из `maintenance` | `mmu-core::transfer` | ✅ цели установки, перенос в другой лаунчер, удаление в Корзину |
| `exporters`, `server_pack`, `modpack_server` | `mmu-core::exporters`, `server` | ✅ строка «Поделиться», .mrpack, CurseForge, сервер |
| `installer`, `single_instance` | `mmu-core::installer`, `mmu-gui` | ✅ ярлыки, реестр, удаление, ссылки `modupdater://`, одна копия |
| `self_update` | `mmu-core::self_update` | ✅ выпуски `rust-v*`, SHA-256, замена .exe, уборка `*.old` |
| `crash_analysis`, `bisect_session`, `launch_history`, снимки `updater` | `mmu-core::crash`, `bisect`, `game`, `snapshots` | ✅ тот же формат снимков и `profile["bisect"]` |
| `cli` | `mmu-core::console`, `mmu-cli` | ✅ параметры и коды возврата Python-версии (и в `mmu.exe`, и в окне), плюс check / update / rollback / detect |
| `java_check`, `loader_check`, `launcher_pack` | `mmu-core::launch_settings`, `loader_check`, `launcher` | ✅ Java и память в instance.cfg и launcher_profiles.json с копией, загрузчик по требованиям модов, версии в mmc-pack.json |
| `config.py` | `mmu-core::config` | ✅ тот же config.json в `%LOCALAPPDATA%\MinecraftModUpdater`; alpha-выпуски — копия в `…\alpha` |
| `content.py` | `mmu-core::content` | ✅ моды, шейдеры, ресурспаки, датапаки (по мирам) |
| `view_model.py`, `query.py` | `mmu-core::view` | ✅ группы, фильтры, метки, поиск (`tag:`, `is:`, `side:`), сортировка |
| каталог, зависимости при установке | `mmu-core::catalog` | ✅ подбор версии, обязательные зависимости, установка журналом |
| `stats.py`, `launch_history.stats` | `mmu-core::stats` | ✅ |
| главное окно, «Моды» | `mmu-gui` | ✅ список с иконками, панель мода, меню, массовые действия, заметки, избранное |
| `modpack_install` (.mrpack) | `mmu-core::modpack` | ✅ подбор выпуска под версию игры, экземпляр Prism/MultiMC, папка, докачка, тот же modpack.json |
| `modpack_update`, `modpack_repair` | `mmu-core::modpack_maint` | ✅ тот же журнал обновления: откат работает из любой версии; карты, сборки CurseForge |
| «Каталог» | `mmu-gui` | ✅ Modrinth и CurseForge: 5 типов контента, панель с галереей, установка, сборки из каталога и файла |
| «История», «Журнал», «Настройки», «Статистика» | `mmu-gui` | ✅ тема, акцент, масштаб, язык, трей, автозапуск |
| `i18n`, `locales/en.json` | `mmu-core::i18n`, `rust/locales/en.json` | ✅ тот же формат словаря; строки окна — через `@tr` |
| `background_check`, `ui/tray.py`, `window/tray.py` | `mmu-core::background`, `mmu-gui` (`tray`, `background`) | ✅ уведомления Windows, только о новых обновлениях |

## План переноса

1. **Ядро проверки.** Дерево зависимостей и недостающие зависимости, кэш (SQLite), закреплённые версии, выключение модов.
2. **Источники.** CurseForge (ключ — переменная окружения при сборке, не в коде), GitHub Releases.
3. **Профили и лаунчеры.** Профили программы, Prism/MultiMC, официальный лаунчер, Modrinth App, CurseForge App,
   определение версии игры.
4. **Окно: основное.** Список модов с иконками, фильтры и поиск, меню мода, уведомления, настройки, тема, язык (en).
5. **Каталог.** Поиск и установка с Modrinth/CurseForge, шейдеры, ресурспаки, датапаки.
6. **Сборки.** Установка .mrpack и CurseForge, обновление, проверка и докачка, перенос, сервер из сборки, экспорт.
7. **Обслуживание.** Снимки, разбор краша, поиск виновника, запуск игры, перенос настроек, «Ускорить сборку».
8. **Выпуск.** Автообновление, иконка и сведения exe, сборка выпуска в CI. Затем слияние с `main` как 4.0.
