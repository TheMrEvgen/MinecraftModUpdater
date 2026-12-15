# Minecraft Mod Updater

[![Latest release](https://img.shields.io/github/v/release/TheMrEvgen/MinecraftModUpdater?include_prereleases&label=release)](https://github.com/TheMrEvgen/MinecraftModUpdater/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/TheMrEvgen/MinecraftModUpdater/total)](https://github.com/TheMrEvgen/MinecraftModUpdater/releases)
[![Tests](https://github.com/TheMrEvgen/MinecraftModUpdater/actions/workflows/tests.yml/badge.svg)](https://github.com/TheMrEvgen/MinecraftModUpdater/actions/workflows/tests.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

A Windows desktop app that keeps Minecraft mods up to date. It finds the modpacks of your launchers, recognizes
installed mods on **Modrinth** and **CurseForge**, installs updates together with required dependencies — and lets you
roll back any change. English and Russian interface.

![Mod list](docs/screenshots/mods.png)

- **Updates you can trust** — every change is recorded and can be undone; a snapshot of the modpack is made before big
  updates; “What's new” shows changelogs before updating; fresh releases can be held back for a few days.
- **Works with your launcher** — Prism Launcher, MultiMC, Modrinth App, CurseForge, Legacy Launcher and the official
  launcher are found automatically. For Prism and the official launcher the app can even update the loader and the
  game version (Forge and NeoForge are installed by their own installer, run by the app).
- **Catalog** — mods, shaders, resource packs, data packs and ready-made modpacks from Modrinth and CurseForge,
  installed with dependencies in one click — into Prism, MultiMC, the official launcher, Modrinth App, CurseForge App
  (import archive) or any folder, together with the maps and data packs of the modpack. Installed modpacks update to
  new versions and keep the mods you added.
- **Move between launchers** — a modpack moves (or is copied) to another launcher with the same game and loader
  versions; a modpack you no longer need can be deleted to the Recycle Bin. Export to `.mrpack` and CurseForge `.zip`.
- **When the game crashes** — crash report analysis (including wrong Java and out of memory, fixed in one click),
  a hint which mod update started the crashes, and an automatic search for the problematic mod by elimination.
- **Your language** — mod descriptions and changelogs can be translated into the interface language; adding a new
  interface language is one file in `locales/`.
- **Safety** — mods are scanned for known malware (fractureiser), mods from GitHub Releases update like the rest,
  and a server pack (.zip) leaves out client-only mods.
- **Background** — tray icon, background update checks for all modpacks with Windows notifications, app self-update.

| | |
|---|---|
| ![Mod details](docs/screenshots/details.png) | ![Catalog](docs/screenshots/catalog.png) |
| ![Statistics](docs/screenshots/statistics.png) | ![Settings](docs/screenshots/settings.png) |

---

## По-русски

Программа для Windows, которая следит за модами Minecraft: находит обновления на [Modrinth](https://modrinth.com)
и [CurseForge](https://www.curseforge.com/minecraft), ставит их вместе с зависимостями и позволяет откатить любое
изменение. Язык интерфейса — в «Настройки → Оформление → Язык / Language».

## Возможности

**Сборки**
- Сборки из Prism Launcher, MultiMC, Modrinth App, CurseForge, Legacy Launcher и официального лаунчера находятся автоматически,
  любую папку игры или сервера можно добавить вручную.
- Моды, шейдеры и ресурспаки — на отдельных вкладках.
- Группы сборок, клонирование, сравнение двух сборок.
- Перенос сборки в другой лаунчер (Prism, MultiMC, Minecraft Launcher, Modrinth App, CurseForge App) с той же версией
  игры и загрузчика — или просто в другую папку из «Настроек сборки».
- Удаление сборки с диска в Корзину; общие папки лаунчеров (например, `.minecraft`) программа целиком не удаляет.
- Перенос настроек игры (управление, графика, звук) из одной сборки в другую.
- «Ускорить сборку»: моды оптимизации под вашу версию игры и загрузчик, без конфликтов с установленными.
- Сервер из готовой сборки одной кнопкой: только серверные моды, настройки, загрузчик и скрипты запуска.

**Обновления**
- Проверка по хэшам файлов: программа точно знает, какая версия установлена.
- Каналы «Только релизы», «Релизы и беты», «Все».
- Недостающие обязательные зависимости ставятся сами; зависимости другого загрузчика не навязываются.
- «Что нового» перед обновлением: списки изменений всех промежуточных версий.
- Закрепление версии мода, чтобы его не трогало «Обновить все».
- Проверка готовности к новой версии Minecraft и переход сборки на неё.
- Моды, для которых нет версии под вашу игру, помечаются «Не для этой версии»; программа сообщит, когда версия
  выйдет. Лишние библиотеки (не нужные ни одному моду) подсвечиваются подсказкой.

**Безопасность**
- Каждая операция записывается и откатывается со страницы «История».
- Снимки всей сборки перед большими изменениями (жёсткие ссылки — почти не занимают места).
- Пока игра запущена, изменения модов заблокированы.
- Проверка целостности: битые архивы и остатки прерванных загрузок.
- Проверка модов на вирусы: признаки червя fractureiser и следы заражения компьютера.

**Игра**
- Кнопка «Играть»: запуск сборки через её лаунчер (или своя команда). Перед запуском — проверка Java и памяти
  с исправлением прямо в настройках лаунчера.
- После вылета — разбор краш-репорта: какие моды упоминаются в ошибке; «не та Java» и «не хватило памяти»
  распознаются отдельно.
- Поиск проблемного мода перебором, вручную или полностью автоматически: программа сама запускает игру,
  ждёт меню или вылета и выключает половину модов, пока не найдёт виновника.

**Каталог Modrinth и CurseForge**
- Поиск с фильтрами по категориям и версиям, страница проекта со скриншотами и версиями, массовая установка.
- Готовые сборки: установка одной кнопкой — новой сборкой в Prism Launcher, MultiMC, Minecraft Launcher (в том
  числе Forge и NeoForge — их установщик программа запускает сама) или Modrinth App, архивом для импорта в
  CurseForge App либо прямо в выбранную папку (загрузчик — в её `versions` для Legacy Launcher, TLauncher и
  похожих). Карты и датапаки сборки ставятся вместе с ней; перед установкой видно, сколько места она займёт.
  Обновление до новой версии сборки — с сохранением ваших модов, настроек и миров.
- Моды, которых нет на Modrinth, опознаются на CurseForge по отпечатку файла и обновляются так же.
  Если автор запретил скачивание сторонними программами, программа откроет страницу файла на сайте.
- Моды, которые выходят только на GitHub, обновляются из выпусков (Releases) репозитория.
- Описания модов и списки изменений переводятся на язык интерфейса — кнопкой «Перевести» или автоматически.

**Удобство**
- Список модов: плоский, «только мои», дерево зависимостей; выбор колонок, компактные строки.
- Поиск с условиями: `tag:оптимизация`, `side:client`, `is:fav`, `status:update`, `size>5mb`, `age>1y`, `-tag:библиотека`.
- Избранное, заметки, свои метки, наборы модов (быстро включить/выключить группу модов), Ctrl+Z.
- Палитра команд Ctrl+K, свои горячие клавиши.
- Темы: системная, тёмная, светлая, OLED, высококонтрастная; цвет акцента, масштаб, картинка в боковой панели.
- Импорт и экспорт `.mrpack`, экспорт сборки для CurseForge (`.zip`: моды с CurseForge — ссылками, остальные и
  настройки — внутри архива), обмен списком модов строкой или файлом, синхронизация по ссылке, JSON для сервера,
  сборка для сервера (.zip) без клиентских модов.
- Установка из самой программы: ярлыки, пункт в «Установке и удалении программ», открытие `.mrpack`
  двойным щелчком и ссылки `modupdater://`.
- Автообновление: программа сама находит новые версии на GitHub, скачивает с проверкой контрольной суммы и
  перезапускается.
- Работа в фоне: значок в трее, автозапуск с Windows, проверка обновлений во всех сборках и уведомления Windows.

## Download / Скачать

**[ModUpdater.exe — latest release](https://github.com/TheMrEvgen/MinecraftModUpdater/releases/latest)** (Windows 10/11).

Code signing: Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) — *application in progress; until it is approved, release builds are
unsigned.* See the [code signing policy](CODE_SIGNING.md) and the [privacy policy](PRIVACY.md).

## Запуск

Скачайте `ModUpdater.exe` со страницы [выпусков](https://github.com/TheMrEvgen/MinecraftModUpdater/releases/latest) — это один файл, установка не обязательна.
При первом запуске можно установить её в профиль пользователя: «Настройки → Установка программы»
(права администратора не нужны).

Данные программы (настройки, кэш, логи): `%LOCALAPPDATA%\MinecraftModUpdater`.

### Из исходников

Нужен Python 3.10 или новее (рекомендуется 3.12).

```bat
pip install -r requirements.txt
python main.py
```

### Консольный режим

Удобен для серверов и планировщика задач:

```bat
python main.py --check --profile "Моя сборка"
python main.py --update-all --game-dir D:\server --game-version 1.21.11 --loader fabric
python main.py --rollback --game-dir D:\server
python main.py --check --fail-on-problems   :: код 4, если в сборке есть проблемы
python main.py --help
```

## Разработка

```bat
pip install -r requirements-dev.txt
python -m pytest -q                       :: юнит-тесты
python tools/ui_checks/run.py             :: проверка интерфейса на песочницах (нужен интернет, ~3 минуты)
python tools/i18n_check.py                :: все ли строки переведены на английский
python -m pyflakes .                      :: проверка кода (то же делает GitHub при каждом коммите)
build.bat                                 :: тесты и сборка .exe в dist/
```

**CurseForge.** Нужен ключ API (console.curseforge.com). В выпусках он встраивается из секрета GitHub
`CURSEFORGE_API_KEY`, локально — переменная окружения `CURSEFORGE_API_KEY` или файл `_build_secrets.py`
(в git не хранится). Без ключа программа работает только с Modrinth.

**Перевод.** Строки интерфейса пишутся по-русски и оборачиваются в `tr("…")` — русский язык живёт в самом коде,
поэтому `ru.json` нет. Переводы лежат в `locales/<код>.json` (ключ — русская строка, `@name` — название языка).
`tools/i18n_wrap.py` размечает новые строки автоматически, `tools/i18n_check.py` показывает непереведённые.

*Свой язык* — один файл, код менять не нужно:

```bat
python tools/i18n_check.py --template uk  :: locales/uk.json со всеми строками и пустыми переводами
python tools/i18n_check.py --lang uk      :: что ещё не переведено
```

Впишите переводы и название языка в `@name` — язык появится в «Настройки → Оформление → Язык». Непереведённые
строки показываются по-русски, а повторный `--template` добавляет новые строки, не трогая готовые.

**Проверка интерфейса.** `tools/ui_checks` запускает настоящее окно программы (без показа на экране) на
песочницах с модами с Modrinth и проходит по основным сценариям: обновление и откат, импорт, каталог, инструменты,
запуск игры с автоматическим поиском проблемного мода. Снимки экрана и логи сохраняются в рабочую папку.

Что изменилось в версиях — в [CHANGELOG.md](CHANGELOG.md).

## Лицензия / License

[MIT](LICENSE) © TheMrEvgen. [Политика конфиденциальности / Privacy policy](PRIVACY.md) ·
[Подпись кода / Code signing policy](CODE_SIGNING.md).
