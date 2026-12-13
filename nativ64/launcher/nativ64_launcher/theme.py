"""The launcher's look: a dark base with neon sunset accents, one stylesheet for the whole app,
and the few building blocks the pages share (cards, list rows, section headings, the sidebar)."""

from __future__ import annotations

import atexit
import shutil
import tempfile
from pathlib import Path

from PySide6 import QtCore, QtGui, QtWidgets
from PySide6.QtCore import Qt, Signal

# Material Design 3 base, from darkest to lightest. The window is the deepest tone; cards lift
# above it as dense matte Surface Containers (no blur).
BASE = "#0D0B14"       # window and page background
SIDEBAR = "#0D0B14"    # the frosted sidebar's own tone (translucent over the content)
CARD = "#171220"       # Surface Container (low): the matte card
CARD_HOVER = "#1E1830"  # Surface Container (medium): inputs, hovered rows
FIELD = "#261E3C"      # Surface Container (high): fields, selected rows
LINE = "#322A48"       # separators and borders
EDGE = "#4A3D66"       # the 1 px light edge of the frosted surfaces

TEXT = "#F4EEFB"
SUBTEXT = "#B6A9D0"
MUTED = "#80749A"      # disabled text

# Accents: the Vieux-City sunset.
PINK = "#FF2A85"
PINK_HI = "#FF5C9E"
ORANGE = "#FF8A3D"
ORANGE_HI = "#FFA466"
YELLOW = "#FFD23F"
TEAL = "#2DE2E6"
PURPLE = "#9B5CFF"
GREEN = "#7EE2A8"
RED = "#FF5C7A"

# The warning card.
DANGER_BG = "#2A111F"
DANGER_LINE = "#7C2645"
DANGER_TEXT = "#FF8098"
DANGER_BUTTON = "#45162F"

# Radii (px). Large cards 20, nested controls 12, and a capsule for primary actions and
# active-tab indicators (a radius larger than half the height makes the capsule).
CARD_RADIUS = 20
BUTTON_RADIUS = 12
FIELD_RADIUS = 12
PILL_RADIUS = 999  # capsule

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

/* Sidebar: frosted glass, the one blurred surface besides the CSD bar (translucent, 1 px edge) */
QFrame#frosted {{
    background: rgba(13, 11, 20, 0.78);
    border: none;
}}
QFrame#sidebar {{
    background: rgba(13, 11, 20, 0.82);
    border-right: 1px solid {EDGE};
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
    border-radius: {PILL_RADIUS}px;
    padding: 3px 13px;
    font-weight: 700;
    font-size: 9.5pt;
}}
QLabel#pill[state="stopped"] {{ background: {FIELD}; color: {SUBTEXT}; }}
QLabel#pill[state="running"] {{ background: {TEAL}; color: #06262a; }}
QLabel#pill[state="busy"] {{ background: {YELLOW}; color: #2a2000; }}
QLabel#footer {{
    color: {SUBTEXT};
}}

/* The client-side-decorated (CSD) title bar: frosted, with the window controls */
QFrame#csdBar {{
    background: rgba(13, 11, 20, 0.74);
    border: none;
    border-bottom: 1px solid {EDGE};
}}
QLabel#csdTitle {{
    color: {SUBTEXT};
    font-size: 9.5pt;
    font-weight: 600;
}}
QPushButton#winMin, QPushButton#winMax, QPushButton#winClose {{
    background: transparent;
    color: {SUBTEXT};
    border: none;
    border-radius: 8px;
    padding: 2px 10px;
    min-width: 14px;
    min-height: 14px;
    font-weight: 700;
    font-size: 10pt;
}}
QPushButton#winMin:hover, QPushButton#winMax:hover {{ background: {CARD_HOVER}; color: {TEXT}; }}
QPushButton#winClose:hover {{ background: {RED}; color: #2a0a12; }}

/* Segmented control (pill group): the active segment is the sunset gradient */
QFrame#segment {{ background: transparent; border: none; }}
QPushButton#segBtn {{
    background: {CARD_HOVER};
    color: {SUBTEXT};
    border: none;
    border-radius: {PILL_RADIUS}px;
    padding: 6px 16px;
    font-weight: 700;
    font-size: 10pt;
}}
QPushButton#segBtn:hover:!checked {{ background: {FIELD}; color: {TEXT}; }}
QPushButton#segBtn:checked {{
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 {PINK}, stop:1 {ORANGE});
    color: #1a0a14;
}}
QPushButton#segBtn:disabled {{ color: {MUTED}; background: {CARD}; }}

/* Material 3 switch */
QPushButton#mdSwitch {{
    background: transparent;
    border: none;
    border-radius: 0px;
    padding: 0;
    min-width: 46px;
    max-width: 46px;
    min-height: 26px;
    max-height: 26px;
}}
QPushButton#mdSwitch:checked {{ background: {PINK}; }}
QPushButton#mdSwitch::indicator {{
    border: none;
    border-radius: 50%;
    width: 20px;
    height: 20px;
    background: #FFFFFF;
    margin: 3px 0 3px 3px;
}}
QPushButton#mdSwitch:unchecked::indicator {{
    background: {FIELD};
    border: 1px solid {LINE};
    margin: 3px 0 3px 23px;
}}

/* VRAM meter */
QFrame#vramMeter {{
    background: {CARD_HOVER};
    border: 1px solid {LINE};
    border-radius: {FIELD_RADIUS}px;
}}
QFrame#vramTrack {{
    background: {FIELD};
    border-radius: 6px;
    border: none;
}}
QFrame#vramFill {{
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 {GREEN}, stop:0.6 {YELLOW}, stop:1 {RED});
    border-radius: 6px;
    border: none;
    min-width: 2px;
}}

/* Cards and rows: dense matte surfaces, no blur */
QFrame#card, QGroupBox {{
    background: {CARD};
    border: 1px solid {LINE};
    border-radius: {CARD_RADIUS}px;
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
    font-size: 19pt;
    font-weight: 800;
    letter-spacing: -0.3px;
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
    border-radius: {CARD_RADIUS}px;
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
    border-radius: {PILL_RADIUS}px;
    padding: 12px 38px;
    font-size: 12.5pt;
    font-weight: 800;
}}
QPushButton#primary:hover {{
    background: qlineargradient(x1:0, y1:0, x2:1, y2:0, stop:0 {PINK_HI}, stop:1 {ORANGE_HI});
}}
QPushButton#primary:disabled {{
    background: {FIELD};
    color: {MUTED};
}}
QPushButton#stop {{
    border-radius: {PILL_RADIUS}px;
    padding: 12px 26px;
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
    background: {CARD_HOVER};
    color: {SUBTEXT};
    border: 1px solid {LINE};
    border-radius: {PILL_RADIUS}px;
    padding: 7px 16px;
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


class SegmentedControl(QtWidgets.QFrame):
    """A row of pill buttons; the checked one is the active choice (the sunset gradient)."""

    changed = Signal(str)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setObjectName("segment")
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)
        self.buttons: list[QtWidgets.QPushButton] = []
        self._group = QtWidgets.QButtonGroup(self)
        self._group.setExclusive(True)
        self._group.buttonClicked.connect(self._clicked)
        self._layout = QtWidgets.QHBoxLayout(self)
        self._layout.setContentsMargins(0, 0, 0, 0)
        self._layout.setSpacing(6)

    def add(self, text: str, value: str, checked: bool = False) -> QtWidgets.QPushButton:
        b = QtWidgets.QPushButton(text)
        b.setObjectName("segBtn")
        b.setCheckable(True)
        b.setProperty("value", value)
        b.setCursor(Qt.CursorShape.PointingHandCursor)
        self._group.addButton(b)
        self.buttons.append(b)
        self._layout.addWidget(b)
        if checked:
            b.setChecked(True)
        return b

    def _clicked(self, button: QtWidgets.QPushButton) -> None:
        self.changed.emit(button.property("value"))

    def value(self) -> str:
        b = self._group.checkedButton()
        return b.property("value") if b else ""

    def set_value(self, value: str) -> None:
        for b in self.buttons:
            if b.property("value") == value:
                b.setChecked(True)
                return


class MdSwitch(QtWidgets.QPushButton):
    """The Material 3 toggle: a track that fills pink when on, a knob that slides."""

    def __init__(self, checked: bool = False, parent=None):
        super().__init__(parent)
        self.setObjectName("mdSwitch")
        self.setCheckable(True)
        self.setChecked(checked)
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.setFocusPolicy(Qt.FocusPolicy.NoFocus)


class VramMeter(QtWidgets.QWidget):
    """A live estimate of VRAM use against the card's video memory.

    `estimated` is in GiB, `available` the card's video memory in GiB (None: not detected).
    The fill is green/yellow/red by how close the estimate is to the limit.
    """

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setObjectName("vramMeter")
        self._estimated = 0.0
        self._available: float | None = None
        self._warn = ""
        outer = QtWidgets.QVBoxLayout(self)
        outer.setContentsMargins(16, 14, 16, 14)
        outer.setSpacing(8)
        top = QtWidgets.QHBoxLayout()
        top.setSpacing(8)
        top.addWidget(label("Estimated VRAM", "sectionTitle"))
        self.badge = QtWidgets.QLabel("")
        self.badge.setObjectName("pill")
        self.badge.setProperty("state", "stopped")
        self.badge.hide()
        top.addWidget(self.badge)
        top.addStretch(1)
        outer.addLayout(top)
        self.track = QtWidgets.QFrame()
        self.track.setObjectName("vramTrack")
        self.fill = QtWidgets.QFrame()
        self.fill.setObjectName("vramFill")
        h = QtWidgets.QHBoxLayout(self.track)
        h.setContentsMargins(0, 0, 0, 0)
        h.addWidget(self.fill)
        h.addStretch(1)
        outer.addWidget(self.track)
        self.caption = label("", "subtitle")
        self.caption.setWordWrap(True)
        outer.addWidget(self.caption)

    def set_estimate(self, estimated: float, available: float | None, warn: str = "") -> None:
        self._estimated = max(0.0, float(estimated))
        self._available = None if available is None else max(0.0, float(available))
        self._warn = warn
        if self._available:
            ratio = self._estimated / self._available
            if ratio >= 1.0:
                state, text = "busy", "Over limit"
            elif ratio >= 0.85:
                state, text = "busy", "Close to limit"
            else:
                state, text = "running", "Within limit"
            self.badge.setProperty("state", state)
            self.badge.setText(text)
            self.badge.show()
            polish(self.badge)
        else:
            self.badge.hide()
        limit = self._available or max(self._estimated, 1.0)
        fraction = min(1.0, self._estimated / limit) if limit else 0.0
        self.fill.setFixedWidth(max(4, int(self.track.width() * fraction)))
        self.caption.setText(self._caption())

    def _caption(self) -> str:
        if self._available:
            used = f"{self._estimated:.1f} of {self._available:.1f} GB"
            headroom = f"{self._available - self._estimated:.1f} GB free"
            text = f"{used} ({headroom})."
        else:
            text = f"{self._estimated:.1f} GB. The card's video memory was not detected."
        if self._warn:
            text += " " + self._warn
        return text

    def resizeEvent(self, event) -> None:
        super().resizeEvent(event)
        self.set_estimate(self._estimated, self._available, self._warn)


class TitleBar(QtWidgets.QFrame):
    """The client-side-decorated (CSD) top strip: the app title on the left and the window
    controls (minimize, maximize, close) on the right. It moves the window when dragged."""

    close_requested = Signal()
    minimize_requested = Signal()
    maximize_requested = Signal()

    def __init__(self, title: str, parent=None):
        super().__init__(parent)
        self.setObjectName("csdBar")
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)
        self.setFixedHeight(38)
        lay = QtWidgets.QHBoxLayout(self)
        lay.setContentsMargins(14, 4, 8, 4)
        lay.setSpacing(6)
        self.title = QtWidgets.QLabel(title)
        self.title.setObjectName("csdTitle")
        lay.addWidget(self.title)
        lay.addStretch(1)
        self.min_btn = QtWidgets.QPushButton("–")
        self.min_btn.setObjectName("winMin")
        self.max_btn = QtWidgets.QPushButton("□")
        self.max_btn.setObjectName("winMax")
        self.close_btn = QtWidgets.QPushButton("✕")
        self.close_btn.setObjectName("winClose")
        for b in (self.min_btn, self.max_btn, self.close_btn):
            b.setCursor(Qt.CursorShape.PointingHandCursor)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.min_btn.clicked.connect(self.minimize_requested)
        self.max_btn.clicked.connect(self.maximize_requested)
        self.close_btn.clicked.connect(self.close_requested)
        lay.addWidget(self.min_btn)
        lay.addWidget(self.max_btn)
        lay.addWidget(self.close_btn)
        self._drag = None

    def mousePressEvent(self, event) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            self._drag = event.globalPosition().toPoint()
            super().mousePressEvent(event)

    def mouseMoveEvent(self, event) -> None:
        if self._drag is not None and event.buttons() & Qt.MouseButton.LeftButton:
            win = self.window()
            h = win.windowHandle()
            if h is not None and h.startSystemMove():
                self._drag = None
                return
            delta = event.globalPosition().toPoint() - self._drag
            self._drag = event.globalPosition().toPoint()
            win.move(win.pos() + delta)
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event) -> None:
        self._drag = None
        super().mouseReleaseEvent(event)

    def mouseDoubleClickEvent(self, event) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            self.maximize_requested.emit()
        super().mouseDoubleClickEvent(event)
