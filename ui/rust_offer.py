"""
Окно-приглашение перейти на версию, переписанную на Rust (в духе окон «что нового» у Discord):
яркая шапка с иконкой программы, короткий заголовок, три-четыре преимущества, большая кнопка.
Бета-выпуск предлагается как тестирование, стабильный — как переход.
"""
import math
from typing import Optional

from PyQt6.QtCore import QPointF, QRectF, QSize, Qt
from PyQt6.QtGui import QColor, QIcon, QLinearGradient, QPainter, QPainterPath, QRadialGradient
from PyQt6.QtWidgets import (
    QDialog, QHBoxLayout, QLabel, QProgressBar, QPushButton, QTextBrowser, QVBoxLayout, QWidget,
)

import icons
from i18n import tr
from ui.widgets import label
from view_model import format_size

WIDTH = 480
HERO_HEIGHT = 190
GRADIENT_MIDDLE = "#2f6bff"
GRADIENT_END = "#8b5cf6"


def _rgba(color: str, alpha: float) -> str:
    c = QColor(color)
    return f"rgba({c.red()}, {c.green()}, {c.blue()}, {alpha})"


class _Hero(QWidget):
    """Шапка: градиент из акцентного цвета, мягкие блики, звёздочки и иконка программы в белой плашке."""

    def __init__(self, dialog: QDialog, accent: str, app_icon: QIcon, badge: str):
        super().__init__(dialog)
        self.dialog = dialog
        self.accent = accent
        self.app_icon = app_icon
        self.setFixedHeight(HERO_HEIGHT)
        self._drag = None

        self.badge = QLabel(badge, self)
        self.badge.setStyleSheet("color: white; background: rgba(0, 0, 0, 0.28); border-radius: 10px; padding: 3px 10px;"
                                 "font-weight: 700; font-size: 8pt; letter-spacing: 1px;")
        self.badge.adjustSize()
        self.badge.move(16, 14)

        self.close_btn = QPushButton(self)
        self.close_btn.setIcon(icons.icon("x", "#ffffff", 16))
        self.close_btn.setObjectName("RustOfferClose")
        self.close_btn.setFixedSize(30, 30)
        self.close_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.close_btn.setToolTip(tr("Напомнить позже"))
        self.close_btn.setStyleSheet("QPushButton { color: white; background: rgba(0, 0, 0, 0.25); border: none;"
                                     "border-radius: 15px; }"
                                     "QPushButton:hover { background: rgba(0, 0, 0, 0.45); }")

    def resizeEvent(self, event):
        self.close_btn.move(self.width() - self.close_btn.width() - 12, 12)
        super().resizeEvent(event)

    def paintEvent(self, event):
        p = QPainter(self)
        p.setRenderHint(QPainter.RenderHint.Antialiasing)
        w, h = self.width(), self.height()

        gradient = QLinearGradient(0, 0, w, h)
        gradient.setColorAt(0.0, QColor(self.accent))
        gradient.setColorAt(0.55, QColor(GRADIENT_MIDDLE))
        gradient.setColorAt(1.0, QColor(GRADIENT_END))
        p.fillRect(self.rect(), gradient)

        for fx, fy, radius, alpha in ((0.12, 0.15, 120, 70), (0.92, 1.0, 150, 60), (0.72, 0.05, 70, 45)):
            glow = QRadialGradient(QPointF(w * fx, h * fy), radius)
            glow.setColorAt(0.0, QColor(255, 255, 255, alpha))
            glow.setColorAt(1.0, QColor(255, 255, 255, 0))
            p.fillRect(self.rect(), glow)

        p.setPen(Qt.PenStyle.NoPen)
        for fx, fy, size, alpha in ((0.2, 0.62, 7, 200), (0.3, 0.3, 4, 150), (0.78, 0.36, 9, 210),
                                    (0.86, 0.68, 4, 140), (0.66, 0.8, 5, 170), (0.14, 0.85, 3, 120)):
            p.setBrush(QColor(255, 255, 255, alpha))
            p.drawPath(self._sparkle(QPointF(w * fx, h * fy), size))

        tile = QRectF(w / 2 - 46, h / 2 - 40, 92, 92)
        for spread, alpha in ((10, 18), (6, 26), (3, 34)):
            shadow = QPainterPath()
            shadow.addRoundedRect(tile.adjusted(-spread, -spread + 6, spread, spread + 6), 26 + spread, 26 + spread)
            p.fillPath(shadow, QColor(0, 0, 0, alpha))
        plate = QPainterPath()
        plate.addRoundedRect(tile, 24, 24)
        p.fillPath(plate, QColor(255, 255, 255))
        if not self.app_icon.isNull():
            self.app_icon.paint(p, tile.adjusted(14, 14, -14, -14).toRect())
        else:
            p.drawPixmap(tile.adjusted(18, 18, -18, -18).toRect(), icons.pixmap("sparkles", self.accent, 56))
        p.end()

    @staticmethod
    def _sparkle(center: QPointF, size: float) -> QPainterPath:
        path = QPainterPath()
        points = []
        for i in range(8):
            angle = math.pi / 4 * i - math.pi / 2
            radius = size if i % 2 == 0 else size * 0.28
            points.append(QPointF(center.x() + math.cos(angle) * radius, center.y() + math.sin(angle) * radius))
        path.moveTo(points[0])
        for point in points[1:]:
            path.lineTo(point)
        path.closeSubpath()
        return path

    def mousePressEvent(self, event):
        if event.button() == Qt.MouseButton.LeftButton:
            self._drag = event.globalPosition().toPoint() - self.dialog.frameGeometry().topLeft()

    def mouseMoveEvent(self, event):
        if self._drag is not None and event.buttons() == Qt.MouseButton.LeftButton:
            self.dialog.move(event.globalPosition().toPoint() - self._drag)

    def mouseReleaseEvent(self, event):
        self._drag = None


class RustMigrationDialog(QDialog):
    """
    Приглашение протестировать (бета) или перейти (стабильная) на версию на Rust, загрузка с прогрессом.
    После exec(): downloaded_path (файл скачан и проверен), skipped («Больше не предлагать»), later («Не сейчас» или ✕).
    """

    def __init__(self, parent, tokens: dict, release, current_version: str, current_size: int, can_install: bool,
                 backup_folder: str):
        super().__init__(parent)
        from rust_migration import size_text
        from workers import SelfUpdateWorker
        self._worker_class = SelfUpdateWorker
        self.tokens = tokens
        self.release = release
        self.can_install = can_install
        self.downloaded_path: Optional[str] = None
        self.skipped = False
        self.later = False
        self.worker = None
        t = tokens
        testing = bool(release.prerelease)

        self.setWindowTitle(tr("Новая версия программы"))
        self.setWindowFlags(Qt.WindowType.FramelessWindowHint | Qt.WindowType.Dialog)
        self.setObjectName("DialogFrame")
        self.setFixedWidth(WIDTH)

        outer = QVBoxLayout(self)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.setSpacing(0)
        app_icon = parent.windowIcon() if parent is not None else QIcon()
        self.hero = _Hero(self, t["accent"], app_icon, tr("БЕТА-ТЕСТ") if testing else tr("НОВАЯ ВЕРСИЯ"))
        self.hero.close_btn.clicked.connect(self._later)
        outer.addWidget(self.hero)

        content = QWidget()
        body = QVBoxLayout(content)
        body.setContentsMargins(28, 22, 28, 22)
        body.setSpacing(14)
        outer.addWidget(content)

        title = label(tr("Попробуйте новый Mod Updater") if testing else tr("Новый Mod Updater уже здесь"), wrap=True)
        title.setAlignment(Qt.AlignmentFlag.AlignCenter)
        title.setStyleSheet(f"color: {t['text']}; font-size: 17pt; font-weight: 800;")
        body.addWidget(title)
        if testing:
            intro = tr("Мы переписали программу на Rust с нуля. Станьте одним из первых, кто попробует версию "
                       "{0}: сборки и настройки переедут сами.", release.version)
        else:
            intro = tr("Версия {0} переписана на Rust: те же сборки и функции, но быстрее и легче. "
                       "У вас сейчас {1}.", release.version, current_version)
        subtitle = label(intro, wrap=True)
        subtitle.setAlignment(Qt.AlignmentFlag.AlignCenter)
        subtitle.setStyleSheet(f"color: {t['text_muted']}; font-size: 10pt;")
        body.addWidget(subtitle)

        new_size = release.size
        if current_size and new_size and current_size / new_size >= 1.5:
            size_title = tr("В {0} раза меньше", f"{current_size / new_size:.0f}")
            size_caption = tr("{0} вместо {1}", size_text(new_size), size_text(current_size))
        elif current_size and new_size:
            size_title = tr("Файл {0}", size_text(new_size))
            size_caption = tr("сейчас {0}", size_text(current_size))
        else:
            size_title = tr("Файл {0}", size_text(new_size))
            size_caption = tr("размер новой программы")
        features = QVBoxLayout()
        features.setSpacing(10)
        for icon_name, head, caption, tooltip in (
                ("flame", tr("Открывается мгновенно"), tr("без распаковки во временную папку при каждом запуске"), ""),
                ("download", size_title, size_caption, ""),
                ("shield", tr("Всё переедет само"), tr("сборки, настройки, заметки и история откатов"), ""),
                ("undo", tr("Можно вернуться"), tr("эта версия останется копией в папке настроек"), backup_folder)):
            features.addWidget(self._feature(icon_name, head, caption, tooltip))
        body.addLayout(features)

        self.notes_toggle = QPushButton(tr("Что нового в {0}", release.version))
        self.notes_toggle.setCursor(Qt.CursorShape.PointingHandCursor)
        self.notes_toggle.setIcon(icons.icon("chevron_right", t["text_muted"]))
        self.notes_toggle.setStyleSheet(f"QPushButton {{ border: none; background: transparent; color: {t['text_muted']};"
                                        f"text-align: left; padding: 2px 0; font-weight: 600; }}"
                                        f"QPushButton:hover {{ color: {t['text']}; }}")
        self.notes_toggle.clicked.connect(self._toggle_notes)
        body.addWidget(self.notes_toggle)
        self.notes = QTextBrowser()
        self.notes.setOpenExternalLinks(True)
        self.notes.setMarkdown((release.notes or tr("_Описание выпуска не указано._"))[:60000])
        self.notes.setFixedHeight(150)
        self.notes.hide()
        body.addWidget(self.notes)

        if testing:
            body.addWidget(self._note(tr("Это тестовая версия: если что-то сломается, вернитесь на прежнюю и напишите нам "
                                         "на GitHub — так вы поможете выпустить стабильную быстрее.")))
        if not can_install:
            body.addWidget(self._note(tr("Переход в один клик работает в собранной программе (.exe). Сейчас программа "
                                         "запущена из исходников — скачайте новую версию со страницы выпуска.")))

        self.progress = QProgressBar()
        self.progress.setTextVisible(False)
        self.progress.setFixedHeight(8)
        self.progress.hide()
        self.progress_text = label("", "Faint", wrap=True)
        self.progress_text.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.progress_text.hide()
        body.addWidget(self.progress)
        body.addWidget(self.progress_text)

        if can_install:
            go_text = tr("Попробовать бету") if testing else tr("Перейти на новую версию")
            self.go_btn = QPushButton(go_text)
            self.go_btn.clicked.connect(self._start)
        else:
            self.go_btn = QPushButton(tr("Открыть страницу выпуска"))
            self.go_btn.clicked.connect(self._open_page)
        self.go_btn.setObjectName("PrimaryButton")
        self.go_btn.setDefault(True)
        self.go_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.go_btn.setMinimumHeight(44)
        self.go_btn.setStyleSheet("font-size: 11pt; font-weight: 700;")
        body.addWidget(self.go_btn)

        self.later_btn = QPushButton(tr("Не сейчас"))
        self.later_btn.setMinimumHeight(38)
        self.later_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.later_btn.clicked.connect(self._later)
        body.addWidget(self.later_btn)

        self.skip_btn = QPushButton(tr("Больше не предлагать эту версию"))
        self.skip_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.skip_btn.setStyleSheet(f"QPushButton {{ border: none; background: transparent; color: {t['text_faint']};"
                                    f"font-size: 9pt; }} QPushButton:hover {{ color: {t['text_muted']};"
                                    f"text-decoration: underline; }}")
        self.skip_btn.clicked.connect(self._skip)
        body.addWidget(self.skip_btn, 0, Qt.AlignmentFlag.AlignHCenter)

    def _feature(self, icon_name: str, head: str, caption: str, tooltip: str) -> QWidget:
        t = self.tokens
        row = QWidget()
        row.setMinimumHeight(42)
        box = QHBoxLayout(row)
        box.setContentsMargins(0, 0, 0, 0)
        box.setSpacing(12)
        tile = QLabel()
        tile.setFixedSize(38, 38)
        tile.setAlignment(Qt.AlignmentFlag.AlignCenter)
        tile.setPixmap(icons.pixmap(icon_name, t["accent"], 20))
        tile.setStyleSheet(f"background: {_rgba(t['accent'], 0.14)}; border-radius: 11px;")
        box.addWidget(tile, 0, Qt.AlignmentFlag.AlignTop)
        text = QVBoxLayout()
        text.setSpacing(1)
        head_label = label(head)
        head_label.setStyleSheet(f"color: {t['text']}; font-weight: 700;")
        caption_label = label(caption)
        caption_label.setStyleSheet(f"color: {t['text_muted']};")
        text.addWidget(head_label)
        text.addWidget(caption_label)
        box.addLayout(text, 1)
        if tooltip:
            row.setToolTip(tooltip)
        return row

    def _note(self, text: str) -> QLabel:
        t = self.tokens
        note = label(text, wrap=True)
        note.setStyleSheet(f"color: {t['text_muted']}; background: {_rgba(t['warning'], 0.10)};"
                           f"border: 1px solid {_rgba(t['warning'], 0.35)}; border-radius: 8px; padding: 8px 10px;")
        return note

    def _toggle_notes(self):
        show = not self.notes.isVisible()
        self.notes.setVisible(show)
        self.notes_toggle.setIcon(icons.icon("chevron_down" if show else "chevron_right", self.tokens["text_muted"]))
        self._fit()

    def sizeHint(self) -> QSize:
        # Переносимый текст: высота зависит от ширины, обычная подсказка её занижает — строки сжимаются
        layout = self.layout()
        layout.activate()
        height = layout.totalHeightForWidth(WIDTH) if layout.hasHeightForWidth() else super().sizeHint().height()
        return QSize(WIDTH, max(height, super().sizeHint().height()))

    def _fit(self):
        height = self.sizeHint().height()
        self.setMinimumHeight(height)
        self.resize(WIDTH, height)

    def showEvent(self, event):
        self._fit()
        super().showEvent(event)

    def _skip(self):
        self.skipped = True
        self.reject()

    def _later(self):
        if self.worker and self.worker.isRunning():
            self._cancel()
            return
        self.later = True
        self.reject()

    def _open_page(self):
        import webbrowser
        webbrowser.open(self.release.page_url)
        self.reject()

    def _start(self):
        from self_update import downloads_folder
        self.skip_btn.hide()
        self.go_btn.setEnabled(False)
        self.go_btn.setText(tr("Скачиваем…"))
        self.later_btn.setText(tr("Отмена"))
        self.later_btn.clicked.disconnect()
        self.later_btn.clicked.connect(self._cancel)
        self.progress.setRange(0, 0)
        self.progress.show()
        self.progress_text.setText(tr("Скачиваем…"))
        self.progress_text.show()
        self.worker = self._worker_class(self.release, downloads_folder())
        self.worker.progress.connect(self._on_progress)
        self.worker.succeeded.connect(self._on_done)
        self.worker.failed.connect(self._on_failed)
        self.worker.start()

    def _on_progress(self, done: int, total: int):
        if total:
            self.progress.setRange(0, 1000)
            self.progress.setValue(int(done * 1000 / total))
            self.progress_text.setText(tr("Скачано {0} из {1}", format_size(done), format_size(total)))
        else:
            self.progress_text.setText(tr("Скачано {0}", format_size(done)))

    def _on_done(self, path: str):
        self.downloaded_path = path
        self.progress_text.setText(tr("Файл проверен — запускаем новую версию…"))
        self.accept()

    def _on_failed(self, error: str):
        if not error:
            self.reject()
            return
        self.progress.hide()
        self.progress_text.setText(tr("Не удалось скачать: {0}", error))
        self.go_btn.setEnabled(True)
        self.go_btn.setText(tr("Повторить"))
        self.later_btn.setText(tr("Закрыть"))
        self.later_btn.clicked.disconnect()
        self.later_btn.clicked.connect(self.reject)

    def _cancel(self):
        if self.worker and self.worker.isRunning():
            self.later_btn.setEnabled(False)
            self.progress_text.setText(tr("Отменяем…"))
            self.worker.stop()
        else:
            self.reject()

    def keyPressEvent(self, event):
        if event.key() == Qt.Key.Key_Escape:
            self._later()
            return
        super().keyPressEvent(event)

    def reject(self):
        if self.worker and self.worker.isRunning():
            self.worker.stop()
            self.worker.wait(5000)
        super().reject()
