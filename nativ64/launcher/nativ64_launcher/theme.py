"""The launcher's look: a dark base with neon sunset accents, one stylesheet for the whole app,
and the few building blocks the pages share (cards, list rows, section headings, the sidebar)."""

from __future__ import annotations

import atexit
import shutil
import tempfile
from pathlib import Path

from PySide6 import QtCore, QtGui, QtWidgets
from PySide6.QtCore import Qt

# Base, from darkest to lightest.
BASE = "#120d1a"  # window and page background
SIDEBAR = "#0c0812"
CARD = "#1e1629"
CARD_HOVER = "#271d35"
FIELD = "#2a2038"  # inputs and secondary buttons
LINE = "#33264a"  # separators and borders
TEXT = "#f4eefa"
SUBTEXT = "#b4a6c8"
MUTED = "#7d6f92"  # disabled text

# Accents.
PINK = "#ff3d8b"
ORANGE = "#ff8c42"
YELLOW = "#ffd23f"
TEAL = "#2de2e6"
PURPLE = "#9b5cff"
GREEN = "#7ee2a8"
RED = "#ff5c7a"

# The warning card.
DANGER_BG = "#2b1120"
DANGER_LINE = "#7c2645"
DANGER_TEXT = "#ff7d98"
DANGER_BUTTON = "#4a1830"

# Buttons and fields are pills: half their height, which the padding and the 10.5 pt font set
# at about 34 px for buttons and 32 px for fields. A larger radius than half the height draws badly.
BUTTON_RADIUS = 16
FIELD_RADIUS = 15

STYLE = f"""
QWidget {{
    color: {TEXT};
    font-size: 10.5pt;
    font-weight: 400;
}}
QMainWindow, QDialog, QWidget#content, QScrollArea, QScrollArea > QWidget > QWidget,
QStackedWidget, QTabWidget::pane {{
    background: {BASE};
}}
QToolTip {{
    background: {CARD};
    color: {TEXT};
    border: 1px solid {LINE};
    padding: 4px;
}}

/* Sidebar */
QFrame#sidebar {{
    background: {SIDEBAR};
    border-right: 1px solid {LINE};
}}
QLabel#appName {{
    font-size: 15pt;
    font-weight: 800;
    color: {TEXT};
}}
QLabel#appTag {{
    color: {PINK};
    font-size: 9pt;
    font-weight: 700;
    letter-spacing: 2px;
}}
QListWidget#nav {{
    background: transparent;
    border: none;
    outline: none;
}}
QListWidget#nav::item {{
    color: {TEXT};
    padding: 9px 10px;
    margin: 2px 4px;
    border-radius: 10px;
}}
QListWidget#nav::item:disabled {{
    color: {SUBTEXT};
    font-weight: 700;
    padding: 16px 10px 4px 10px;
    margin: 0px;
    background: transparent;
}}
QListWidget#nav::item:hover:!selected:enabled {{
    background: {CARD};
}}
QListWidget#nav::item:selected {{
    color: #ffffff;
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 #5a1f4f, stop:1 #2c1a45);
    border-left: 3px solid {PINK};
}}

/* Header */
QFrame#header {{
    background: {BASE};
    border-bottom: 1px solid {LINE};
}}
QLabel#pageTitle {{
    font-size: 14pt;
    font-weight: 800;
}}
QLabel#pill {{
    border-radius: 11px;
    padding: 3px 12px;
    font-weight: 700;
    font-size: 9.5pt;
}}
QLabel#pill[state="stopped"] {{ background: {FIELD}; color: {SUBTEXT}; }}
QLabel#pill[state="running"] {{ background: {TEAL}; color: #06262a; }}
QLabel#pill[state="busy"] {{ background: {YELLOW}; color: #2a2000; }}
QLabel#footer {{
    color: {SUBTEXT};
}}

/* Cards and rows */
QFrame#card, QGroupBox {{
    background: {CARD};
    border: 1px solid {LINE};
    border-radius: 14px;
}}
QGroupBox {{
    margin-top: 28px;
    padding: 14px 10px 10px 10px;
    font-size: 11.5pt;
    font-weight: 800;
}}
QGroupBox::title {{
    subcontrol-origin: margin;
    subcontrol-position: top left;
    left: 4px;
    padding: 0 4px 6px 4px;
    color: {TEXT};
    font-weight: 800;
    font-size: 11.5pt;
}}
QFrame#card QLabel, QGroupBox QLabel, QFrame#row, QFrame#row QLabel {{
    background: transparent;
}}
QFrame#row {{
    border: none;
    border-top: 1px solid {LINE};
    border-radius: 0px;
}}
QFrame#row[first="true"] {{
    border-top: none;
}}
QLabel#heroTitle {{
    font-size: 17pt;
    font-weight: 800;
}}
QLabel#heading {{
    font-size: 11.5pt;
    font-weight: 800;
    padding-top: 6px;
}}
QLabel#rowTitle {{
    font-weight: 700;
}}
QLabel#subtitle, QLabel#rowSubtitle {{
    color: {SUBTEXT};
}}
QFrame#danger {{
    background: {DANGER_BG};
    border: 1px solid {DANGER_LINE};
    border-radius: 14px;
}}
QFrame#danger QLabel {{
    background: transparent;
}}
QLabel#dangerTitle {{
    color: {DANGER_TEXT};
    font-weight: 800;
    font-size: 11.5pt;
}}
QLabel#dangerIcon {{
    color: {YELLOW};
    font-size: 26pt;
}}
QLabel#warn {{
    color: {ORANGE};
}}

/* Buttons */
QPushButton, QToolButton {{
    background: {FIELD};
    color: {TEXT};
    border: 1px solid {LINE};
    border-radius: {BUTTON_RADIUS}px;
    padding: 7px 16px;
    font-weight: 700;
}}
QPushButton:hover, QToolButton:hover {{
    background: {CARD_HOVER};
    border-color: {PURPLE};
}}
QPushButton:pressed, QToolButton:pressed {{
    background: {LINE};
}}
QPushButton:checked {{
    border-color: {TEAL};
}}
QPushButton:disabled, QToolButton:disabled {{
    color: {MUTED};
    background: {CARD};
    border-color: {CARD};
}}
QToolButton[popupMode="1"] {{
    padding-right: 34px;
}}
QToolButton::menu-button {{
    border: none;
    border-left: 1px solid {LINE};
    border-top-right-radius: {BUTTON_RADIUS}px;
    border-bottom-right-radius: {BUTTON_RADIUS}px;
    width: 24px;
}}
QPushButton#primary {{
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 {PINK}, stop:1 {ORANGE});
    color: #1a0a14;
    border: none;
    border-radius: 22px;
    padding: 11px 34px;
    font-size: 12pt;
    font-weight: 800;
}}
QPushButton#primary:hover {{
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 #ff5c9e, stop:1 #ffa060);
}}
QPushButton#primary:disabled {{
    background: {FIELD};
    color: {MUTED};
}}
QPushButton#stop {{
    border-radius: 22px;
    padding: 11px 24px;
}}
QPushButton#stop:disabled {{
    border: 1px solid {LINE};
    background: transparent;
}}
QPushButton#stop:enabled {{
    border-color: {RED};
    color: {DANGER_TEXT};
}}
QPushButton#dangerButton {{
    background: {DANGER_BUTTON};
    color: {DANGER_TEXT};
    border: none;
    border-radius: 18px;
    padding: 9px 22px;
}}
QPushButton#dangerButton:hover {{
    background: #5c1e3b;
}}

/* Inputs */
QComboBox, QLineEdit, QSpinBox {{
    background: {FIELD};
    color: {TEXT};
    border: 1px solid {LINE};
    border-radius: {FIELD_RADIUS}px;
    padding: 5px 12px;
    selection-background-color: {PINK};
}}
QComboBox:hover, QLineEdit:focus {{
    border-color: {PURPLE};
}}
QComboBox:disabled {{
    color: {MUTED};
}}
QComboBox::drop-down {{
    subcontrol-origin: padding;
    subcontrol-position: center right;
    border: none;
    width: 26px;
}}
QComboBox {{
    padding-right: 30px;
}}
QComboBox QAbstractItemView {{
    background: {CARD};
    color: {TEXT};
    border: 1px solid {LINE};
    selection-background-color: #5a1f4f;
    outline: none;
}}
QPlainTextEdit, QTextEdit, QTreeWidget, QTableWidget, QListWidget {{
    background: {SIDEBAR};
    color: {TEXT};
    border: 1px solid {LINE};
    border-radius: 10px;
    selection-background-color: #5a1f4f;
}}
QHeaderView::section {{
    background: {CARD};
    color: {SUBTEXT};
    border: none;
    border-bottom: 1px solid {LINE};
    padding: 5px;
    font-weight: 700;
}}
QTableCornerButton::section {{
    background: {CARD};
    border: none;
}}
QProgressBar {{
    background: {FIELD};
    border: none;
    border-radius: 6px;
    height: 12px;
    text-align: center;
    color: {TEXT};
}}
QProgressBar::chunk {{
    border-radius: 6px;
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 {PURPLE}, stop:0.5 {PINK}, stop:1 {ORANGE});
}}
QCheckBox::indicator {{
    width: 16px;
    height: 16px;
    border-radius: 4px;
    border: 1px solid {LINE};
    background: {FIELD};
}}
QCheckBox::indicator:checked {{
    background: {PINK};
    border-color: {PINK};
}}

/* Settings sub-pages as pills */
QTabWidget::pane {{
    border: none;
    top: 6px;
}}
QTabBar::tab {{
    background: {CARD};
    color: {SUBTEXT};
    border: 1px solid {LINE};
    border-radius: 14px;
    padding: 6px 14px;
    margin: 0 6px 0 0;
    font-weight: 700;
}}
QTabBar::tab:selected {{
    background: #3a1a40;
    color: #ffffff;
    border-color: {PINK};
}}
QTabBar::tab:hover:!selected {{
    color: {TEXT};
    border-color: {PURPLE};
}}

/* Scroll bars */
QScrollBar:vertical {{
    background: transparent;
    width: 10px;
    margin: 2px;
}}
QScrollBar::handle:vertical {{
    background: {LINE};
    border-radius: 4px;
    min-height: 30px;
}}
QScrollBar::handle:vertical:hover {{
    background: {PURPLE};
}}
QScrollBar:horizontal {{
    background: transparent;
    height: 10px;
    margin: 2px;
}}
QScrollBar::handle:horizontal {{
    background: {LINE};
    border-radius: 4px;
    min-width: 30px;
}}
QScrollBar::add-line, QScrollBar::sub-line, QScrollBar::add-page, QScrollBar::sub-page {{
    background: none;
    border: none;
    width: 0;
    height: 0;
}}
QSplitter::handle {{
    background: {LINE};
}}
QMenu {{
    background: {CARD};
    border: 1px solid {LINE};
    padding: 4px;
}}
QMenu::item {{
    padding: 6px 18px;
    border-radius: 6px;
}}
QMenu::item:selected {{
    background: #5a1f4f;
}}
QLabel a {{
    color: {TEAL};
}}
"""


def apply(app: QtWidgets.QApplication) -> None:
    """The Fusion style with a dark palette and the stylesheet, once per application."""
    if app.property("nativ64_theme"):
        return
    app.setProperty("nativ64_theme", True)
    app.setStyle("Fusion")
    pal = QtGui.QPalette()
    roles = QtGui.QPalette.ColorRole
    for role, color in ((roles.Window, BASE), (roles.WindowText, TEXT), (roles.Base, SIDEBAR),
                        (roles.AlternateBase, CARD), (roles.Text, TEXT), (roles.Button, FIELD),
                        (roles.ButtonText, TEXT), (roles.ToolTipBase, CARD), (roles.ToolTipText, TEXT),
                        (roles.Highlight, PINK), (roles.HighlightedText, "#1a0a14"), (roles.Link, TEAL),
                        (roles.PlaceholderText, SUBTEXT), (roles.BrightText, YELLOW)):
        pal.setColor(role, QtGui.QColor(color))
    for role in (roles.Text, roles.WindowText, roles.ButtonText):
        pal.setColor(QtGui.QPalette.ColorGroup.Disabled, role, QtGui.QColor(MUTED))
    app.setPalette(pal)
    app.setStyleSheet(STYLE + arrow_style(arrow_images()))


ARROWS = {"down": (SUBTEXT, False), "down-hover": (TEXT, False), "down-off": (MUTED, False),
          "up": (SUBTEXT, True), "up-off": (MUTED, True)}


def arrow_images(folder: Path | None = None) -> dict[str, str]:
    """Draws the chevrons the dropdowns and spin boxes show, at 1x and 2x (Qt picks the @2x file on
    HiDPI screens), and returns each name's path. A stylesheet can only take an arrow from a file,
    so they go to a temporary folder removed at exit."""
    if folder is None:
        folder = Path(tempfile.mkdtemp(prefix="nativ64-launcher-"))
        atexit.register(shutil.rmtree, folder, True)
    out = {}
    for name, (color, up) in ARROWS.items():
        for scale, suffix in ((1, ""), (2, "@2x")):
            w, h = 12 * scale, 8 * scale
            pix = QtGui.QPixmap(w, h)
            pix.fill(Qt.GlobalColor.transparent)
            p = QtGui.QPainter(pix)
            p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
            p.setPen(QtGui.QPen(QtGui.QColor(color), 1.8 * scale, Qt.PenStyle.SolidLine,
                                Qt.PenCapStyle.RoundCap, Qt.PenJoinStyle.RoundJoin))
            top, bottom = 2 * scale, h - 2 * scale
            a, b = (bottom, top) if up else (top, bottom)
            p.drawPolyline([QtCore.QPointF(2 * scale, a), QtCore.QPointF(w / 2, b),
                            QtCore.QPointF(w - 2 * scale, a)])
            p.end()
            pix.save(str(folder / f"{name}{suffix}.png"))
        out[name] = (folder / f"{name}.png").as_posix()
    return out


def arrow_style(img: dict[str, str]) -> str:
    """The rules that put the drawn chevrons on combo boxes and spin boxes. Styling ::drop-down
    turns off the arrow Qt would draw itself, so without these the boxes show none."""
    return f"""
QComboBox::down-arrow {{ image: url("{img['down']}"); width: 12px; height: 8px; }}
QComboBox::down-arrow:hover, QComboBox::down-arrow:on {{ image: url("{img['down-hover']}"); }}
QComboBox::down-arrow:disabled {{ image: url("{img['down-off']}"); }}
QSpinBox::up-button, QSpinBox::down-button {{ border: none; width: 20px; }}
QSpinBox::up-arrow {{ image: url("{img['up']}"); width: 12px; height: 8px; }}
QSpinBox::down-arrow {{ image: url("{img['down']}"); width: 12px; height: 8px; }}
QSpinBox::up-arrow:disabled {{ image: url("{img['up-off']}"); }}
QSpinBox::down-arrow:disabled {{ image: url("{img['down-off']}"); }}
QToolButton::menu-arrow {{ image: url("{img['down']}"); width: 12px; height: 8px; }}
QToolButton::menu-arrow:disabled {{ image: url("{img['down-off']}"); }}
"""


def polish(widget: QtWidgets.QWidget) -> None:
    """Re-reads the stylesheet after a dynamic property changed."""
    widget.style().unpolish(widget)
    widget.style().polish(widget)


def icon(kind: str, color: str, size: int = 36) -> QtGui.QIcon:
    """A small line icon drawn in one colour: play, gear, refresh, clock, save, folder or help."""
    pix = QtGui.QPixmap(size, size)
    pix.fill(Qt.GlobalColor.transparent)
    p = QtGui.QPainter(pix)
    p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
    c = QtGui.QColor(color)
    pen = QtGui.QPen(c, size / 12, Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap, Qt.PenJoinStyle.RoundJoin)
    p.setPen(pen)
    m = size / 6
    box = QtCore.QRectF(m, m, size - 2 * m, size - 2 * m)
    mid = box.center()
    if kind == "play":
        tri = QtGui.QPolygonF([QtCore.QPointF(box.left() + m / 2, box.top()),
                               QtCore.QPointF(box.right(), mid.y()),
                               QtCore.QPointF(box.left() + m / 2, box.bottom())])
        p.setBrush(c)
        p.drawPolygon(tri)
    elif kind == "gear":
        import math
        r_out, r_in = box.width() / 2, box.width() / 2 * 0.72
        path = QtGui.QPainterPath()
        teeth = 8
        for i in range(teeth * 2):
            a0 = math.pi * 2 * i / (teeth * 2)
            a1 = math.pi * 2 * (i + 1) / (teeth * 2)
            r = r_out if i % 2 == 0 else r_in
            pts = [QtCore.QPointF(mid.x() + r * math.cos(a), mid.y() + r * math.sin(a)) for a in (a0, a1)]
            if i == 0:
                path.moveTo(pts[0])
            else:
                path.lineTo(pts[0])
            path.lineTo(pts[1])
        path.closeSubpath()
        p.drawPath(path)
        p.drawEllipse(mid, r_in * 0.4, r_in * 0.4)
    elif kind == "refresh":
        p.drawArc(box, 60 * 16, 270 * 16)
        p.drawArc(box, 240 * 16, 0)
        tip = QtCore.QPointF(mid.x() + box.width() / 2 * 0.5, box.top() + box.height() * 0.07)
        p.drawLine(tip, tip + QtCore.QPointF(m * 1.1, 0))
        p.drawLine(tip, tip + QtCore.QPointF(0, m * 1.1))
    elif kind == "clock":
        p.drawEllipse(box)
        p.drawLine(mid, QtCore.QPointF(mid.x(), box.top() + m))
        p.drawLine(mid, QtCore.QPointF(mid.x() + m * 1.1, mid.y() + m * 0.6))
    elif kind == "save":
        p.drawRoundedRect(box, m / 2, m / 2)
        p.drawRect(QtCore.QRectF(box.left() + m, box.top(), box.width() - 2 * m, box.height() * 0.32))
        p.drawRect(QtCore.QRectF(box.left() + m * 0.9, mid.y() + m * 0.3, box.width() - 1.8 * m, box.height() * 0.3))
    elif kind == "folder":
        path = QtGui.QPainterPath()
        path.moveTo(box.left(), box.bottom())
        path.lineTo(box.left(), box.top() + m * 0.6)
        path.lineTo(box.left() + box.width() * 0.4, box.top() + m * 0.6)
        path.lineTo(box.left() + box.width() * 0.5, box.top() + m * 1.3)
        path.lineTo(box.right(), box.top() + m * 1.3)
        path.lineTo(box.right(), box.bottom())
        path.closeSubpath()
        p.drawPath(path)
    elif kind == "help":
        p.drawEllipse(box)
        f = p.font()
        f.setPixelSize(int(box.height() * 0.7))
        f.setBold(True)
        p.setFont(f)
        p.drawText(box, Qt.AlignmentFlag.AlignCenter, "?")
    p.end()
    out = QtGui.QIcon()
    out.addPixmap(pix, QtGui.QIcon.Mode.Normal)
    out.addPixmap(pix, QtGui.QIcon.Mode.Selected)
    return out


def label(text: str = "", name: str = "", cls=QtWidgets.QLabel, wrap: bool = False) -> QtWidgets.QLabel:
    w = cls(text)
    if name:
        w.setObjectName(name)
    w.setWordWrap(wrap)
    return w


class Card(QtWidgets.QFrame):
    """A rounded panel; `name` "danger" makes it the red warning card."""

    def __init__(self, name: str = "card"):
        super().__init__()
        self.setObjectName(name)
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)


class ListCard(Card):
    """Rows of title and subtitle on the left and controls on the right, with a line between rows."""

    def __init__(self):
        super().__init__()
        self.rows = QtWidgets.QVBoxLayout(self)
        self.rows.setContentsMargins(0, 2, 0, 2)
        self.rows.setSpacing(0)

    def add_row(self, title, subtitle: QtWidgets.QWidget | None = None,
                *controls: QtWidgets.QWidget) -> QtWidgets.QFrame:
        row = QtWidgets.QFrame()
        row.setObjectName("row")
        row.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)
        row.setProperty("first", self.rows.count() == 0)
        h = QtWidgets.QHBoxLayout(row)
        h.setContentsMargins(18, 10, 14, 10)
        h.setSpacing(10)
        text = QtWidgets.QVBoxLayout()
        text.setSpacing(2)
        if isinstance(title, str):
            title = label(title, "rowTitle")
        text.addWidget(title)
        if subtitle is not None:
            subtitle.setObjectName(subtitle.objectName() or "rowSubtitle")
            text.addWidget(subtitle)
        h.addLayout(text, 1)
        for c in controls:
            if isinstance(c, QtWidgets.QLayout):
                h.addLayout(c)
            else:
                h.addWidget(c, 0, Qt.AlignmentFlag.AlignVCenter)
        self.rows.addWidget(row)
        return row


class SideNav(QtWidgets.QStackedWidget):
    """The pages, chosen from a sidebar list grouped under headings. It answers the calls the
    launcher made of its old tab widget (addTab, tabText, indexOf, setCurrentWidget...)."""

    def __init__(self):
        super().__init__()
        self.nav = QtWidgets.QListWidget()
        self.nav.setObjectName("nav")
        self.nav.setIconSize(QtCore.QSize(18, 18))
        self.nav.setVerticalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.nav.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.nav.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._names: list[str] = []
        self._rows: list[int] = []
        self.nav.currentRowChanged.connect(self._row_changed)
        self.currentChanged.connect(self._page_changed)

    def add_group(self, title: str) -> None:
        item = QtWidgets.QListWidgetItem(title)
        item.setFlags(Qt.ItemFlag.NoItemFlags)
        self.nav.addItem(item)

    def addTab(self, page: QtWidgets.QWidget, name: str, icon: QtGui.QIcon | None = None) -> int:
        index = self.addWidget(page)
        lay = page.layout()
        if lay is not None and not page.property("ownMargins") and lay.contentsMargins().left() < 20:
            lay.setContentsMargins(28, 16, 28, 10)
        item = QtWidgets.QListWidgetItem(icon or QtGui.QIcon(), name)
        self.nav.addItem(item)
        self._names.append(name)
        self._rows.append(self.nav.count() - 1)
        if index == 0:
            self.nav.setCurrentRow(self._rows[0])
        return index

    def tabText(self, index: int) -> str:
        return self._names[index]

    def setTabVisible(self, page: QtWidgets.QWidget, visible: bool) -> None:
        """Shows or hides a page's entry; a hidden page shown goes back to the first."""
        index = self.indexOf(page)
        if index < 0:
            return
        self.nav.item(self._rows[index]).setHidden(not visible)
        if not visible and self.currentIndex() == index:
            self.setCurrentIndex(0)

    def isTabVisible(self, page: QtWidgets.QWidget) -> bool:
        index = self.indexOf(page)
        return index >= 0 and not self.nav.item(self._rows[index]).isHidden()

    def setCurrentIndex(self, index: int) -> None:
        super().setCurrentIndex(index)

    def _row_changed(self, row: int) -> None:
        if row in self._rows:
            self.setCurrentIndex(self._rows.index(row))

    def _page_changed(self, index: int) -> None:
        if 0 <= index < len(self._rows) and self.nav.currentRow() != self._rows[index]:
            self.nav.setCurrentRow(self._rows[index])


class Pill(QtWidgets.QLabel):
    """The run state in the header: stopped, running or busy."""

    def __init__(self):
        super().__init__("Stopped")
        self.setObjectName("pill")
        self.show_state("Stopped", "stopped")

    def show_state(self, text: str, state: str) -> None:
        if self.text() == text and self.property("state") == state:
            return
        self.setText(text)
        self.setProperty("state", state)
        polish(self)
