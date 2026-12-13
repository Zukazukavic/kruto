"""The launcher window and its pages."""

from __future__ import annotations

import html
import os
import subprocess
import threading
import time
from collections import deque
from pathlib import Path

from PySide6 import QtCore, QtGui, QtWidgets
from PySide6.QtCore import Qt, Signal

from . import WINDOW_TITLE, checksums, history, saves, theme, vram, ziplogs
from . import core as core_mod
from . import prepare as prep
from .core import Core, PAD_PREFERENCE, picker_rows
from .larp_saves import Importer
from .save_import_dialog import ImportDialog
from .paths import mask_user, write_game_dir
from .runs import RunError, RunRecord
from .settings import ENGINE_LABELS, ENGINES

README = Path(__file__).resolve().parents[3] / "README.md"

TAIL_START = 512 << 10  # bytes of an existing log read when following it
TAIL_MOST = 4 << 20  # most bytes read a tick; beyond, jump ahead
TAIL_LINES = 40
PLAYER_SIZE = (1200, 780)


class Label(QtWidgets.QLabel):
    """A label whose text never shows the user's name in a path (`mask_user`)."""

    def __init__(self, text: str = "", *args):
        super().__init__(mask_user(text), *args)

    def setText(self, text: str) -> None:
        super().setText(mask_user(text))


class StatusLabel(Label):
    """A small coloured pill: green for ok, red for missing, yellow for anything to look at."""

    TINTS = {"ok": (theme.GREEN, "#163325"), "missing": (theme.RED, "#3a1422")}

    def setText(self, text: str) -> None:
        super().setText(text)
        key = "ok" if text in {"ok", "saved"} else text
        color, bg = self.TINTS.get(key, (theme.YELLOW, "#33290c"))
        if not text:
            self.setStyleSheet("")
            return
        self.setStyleSheet(f"color: {color}; background: {bg}; border-radius: 9px; padding: 2px 10px;"
                           " font-weight: bold")


class TextView(QtWidgets.QPlainTextEdit):
    """A read-only text box (log lines, differences) that masks paths the same way."""

    def setPlainText(self, text: str) -> None:
        super().setPlainText(mask_user(text))


def fixed_font() -> QtGui.QFont:
    return QtGui.QFontDatabase.systemFont(QtGui.QFontDatabase.SystemFont.FixedFont)


def open_path(path: Path) -> None:
    try:
        subprocess.Popen(["xdg-open", str(path)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, start_new_session=True)
    except OSError:
        pass


def human_size(n: int) -> str:
    for unit in ("B", "KiB", "MiB", "GiB"):
        if n < 1024 or unit == "GiB":
            return f"{n:.0f} {unit}" if unit == "B" else f"{n:.1f} {unit}"
        n /= 1024
    return str(n)


def when(t: float) -> str:
    return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(t))


def run_in_thread(fn, *args) -> threading.Thread:
    t = threading.Thread(target=fn, args=args, daemon=True)
    t.start()
    return t


class Bridge(QtCore.QObject):
    """Signals emitted from worker threads, delivered in the window's thread."""
    history_row = Signal(int, object)
    history_done = Signal(int)
    check_done = Signal(int, str)
    run_summary = Signal(object)
    files_progress = Signal(int, int, str)
    files_done = Signal(object, str)


# Settings


def fill_card_picker(combo, core):
    switch = core.table.by_id("card")
    with QtCore.QSignalBlocker(combo):
        combo.clear()
        combo.addItem(f"Automatic: {core.paths.card_name(switch.default)}", None)
        for choice in switch.choices:
            name = core.paths.card_name(choice.value)
            combo.addItem(f"{choice.label}: {name}" if name != choice.label else name, choice.value)
        pinned = core.store.own().values.get("card")
        combo.setCurrentIndex(max(0, combo.findData(pinned)) if pinned else 0)


class SettingsPage(QtWidgets.QWidget):
    changed = Signal()
    preset_changed = Signal()
    engine_changed = Signal()

    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        self.combos: dict[str, QtWidgets.QComboBox] = {}
        # Each switch's widgets and each section's box with its switches: shown under their engines.
        self.rows: dict[str, list[QtWidgets.QWidget]] = {}
        self.section_boxes: list[tuple[QtWidgets.QGroupBox, list]] = []
        self._stamp = None
        self.pad_inventory = ""

        self.tabs = QtWidgets.QTabWidget()
        outer = QtWidgets.QVBoxLayout(self)
        outer.addWidget(self.tabs)
        self.graphics_sections = {}
        pages = {}
        for pid, label in core.table.pages:
            scroll = QtWidgets.QScrollArea(self)
            scroll.setWidgetResizable(True)
            scroll.setFrameShape(QtWidgets.QFrame.Shape.NoFrame)
            panel = QtWidgets.QWidget()
            scroll.setWidget(panel)
            layout = QtWidgets.QVBoxLayout(panel)
            pages[pid] = layout
            self.tabs.addTab(scroll, label)
            switches = [s for s in core.table.switches if s.page == pid]
            for section in dict.fromkeys(s.section for s in switches):
                box = QtWidgets.QGroupBox(section or label)
                if pid == "graphics":
                    self.graphics_sections[section] = box
                grid = QtWidgets.QGridLayout(box)
                grid.setColumnStretch(1, 1)
                layout.addWidget(box)
                row = 0
                for switch in switches:
                    if switch.section == section:
                        row = self._add_switch(grid, row, switch)
                self.section_boxes.append((box, [s for s in switches if s.section == section]))

        extra_box = QtWidgets.QGroupBox("Extra variables")
        ev = QtWidgets.QVBoxLayout(extra_box)
        self.extra = QtWidgets.QLineEdit()
        self.extra.setPlaceholderText("VAR=value VAR2=value (-u VAR unsets)")
        self.extra.setFont(fixed_font())
        self.extra.editingFinished.connect(self._extra_done)
        note = Label("Applied last, over everything above. The input variables stay unset.")
        note.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
        ev.addWidget(self.extra)
        ev.addWidget(note)
        self.errors = Label()
        self.errors.setWordWrap(True)
        ev.addWidget(self.errors)
        advanced = pages["advanced"]
        advanced.insertWidget(0, extra_box)
        self.tools = QtWidgets.QHBoxLayout()
        advanced.addLayout(self.tools)
        profiles = pages["profiles"]
        pbox = QtWidgets.QGroupBox("Presets")
        pg = QtWidgets.QGridLayout(pbox)
        self.preset = QtWidgets.QComboBox()
        self.load_btn = QtWidgets.QPushButton("Load")
        self.save_btn = QtWidgets.QPushButton("Save current as…")
        self.del_btn = QtWidgets.QPushButton("Delete")
        self.rename_btn = QtWidgets.QPushButton("Rename…")
        self.export_btn = QtWidgets.QPushButton("Export…")
        self.import_btn = QtWidgets.QPushButton("Import…")
        self.load_btn.clicked.connect(self._load_preset)
        self.save_btn.clicked.connect(self._save_preset)
        self.del_btn.clicked.connect(self._delete_preset)
        self.rename_btn.clicked.connect(self._rename_preset)
        self.export_btn.clicked.connect(self._export_preset)
        self.import_btn.clicked.connect(self._import_preset)
        self.preset.currentIndexChanged.connect(lambda _i: self._preset_buttons())
        pg.addWidget(self.preset, 0, 0, 1, 2)
        pg.addWidget(self.load_btn, 0, 2)
        pg.addWidget(self.save_btn, 1, 0, 1, 2)
        pg.addWidget(self.del_btn, 1, 2)
        pg.addWidget(self.rename_btn, 2, 0)
        pg.addWidget(self.export_btn, 2, 1)
        pg.addWidget(self.import_btn, 2, 2)
        self.profile_list = Label()
        self.profile_list.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
        pg.addWidget(self.profile_list, 3, 0, 1, 3)
        self.profile_about = Label()
        self.profile_about.setWordWrap(True)
        pg.addWidget(self.profile_about, 4, 0, 1, 3)
        profiles.addWidget(pbox)
        self.defaults_btn = QtWidgets.QPushButton("Back to defaults")
        self.defaults_btn.clicked.connect(self._defaults)
        profiles.addWidget(self.defaults_btn)
        diff_label = Label("<b>Next run differs from the defaults in</b>")
        advanced.addWidget(diff_label)
        self.diff = TextView()
        self.diff.setReadOnly(True)
        self.diff.setFont(fixed_font())
        self.diff.setLineWrapMode(QtWidgets.QPlainTextEdit.LineWrapMode.WidgetWidth)
        advanced.addWidget(self.diff, 1)
        files = Label(f"Settings: {core.paths.own_settings}")
        files.setWordWrap(True)
        files.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
        files.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        advanced.addWidget(files)
        for layout in pages.values():
            layout.addStretch()

        self.refresh()
        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self._poll_files)
        self.timer.start(2000)

    def _add_switch(self, grid, row, s):
        name = html.escape(s.label)
        if s.experiment:
            name += f' <span style="color:{theme.ORANGE}">experiment</span>'
        title = Label(f"<b>{name}</b>")
        title.setWordWrap(True)
        text = s.description
        if s.apply == "card":
            text += " On this computer: " + ", ".join(
                f"{c.label} is the card whose name holds \u201c{self.core.paths.card_name(c.value)}\u201d"
                for c in s.choices) + "."
        desc = Label(text)
        desc.setWordWrap(True)
        desc.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
        combo = QtWidgets.QComboBox()
        combo.setMinimumWidth(200)
        combo.setSizeAdjustPolicy(QtWidgets.QComboBox.SizeAdjustPolicy.AdjustToContents)
        for widget in (title, desc, combo):
            widget.setToolTip(f"{s.var or s.id}: stored in settings.json")
        # Choosing the already displayed card still pins the vendor.
        picked = combo.activated if s.apply == "card" else combo.currentIndexChanged
        picked.connect(lambda _i, sid=s.id: self._picked(sid))
        if s.free:
            # a value may be typed in; it is stored when the typing ends
            combo.setEditable(True)
            combo.setInsertPolicy(QtWidgets.QComboBox.InsertPolicy.NoInsert)
            combo.lineEdit().editingFinished.connect(lambda sid=s.id: self._typed(sid))
        self.combos[s.id] = combo
        self.rows[s.id] = [title, desc, combo]
        grid.addWidget(title, row, 0, 1, 2)
        grid.addWidget(combo, row, 2, 2, 1, Qt.AlignmentFlag.AlignTop)
        grid.addWidget(desc, row + 1, 0, 1, 2)
        row += 2
        if s.id == PAD_PREFERENCE:
            self.detect_btn = QtWidgets.QPushButton("Detect controllers")
            self.show_devices = QtWidgets.QCheckBox("Show all devices")
            self.show_devices.toggled.connect(self.refresh)
            grid.addWidget(self.detect_btn, row, 0)
            grid.addWidget(self.show_devices, row, 1)
            self.rows[s.id] += [self.detect_btn, self.show_devices]
            row += 1
        return row

    def show_engine(self) -> None:
        """Only the switches of the engine in use are shown; the others keep their values."""
        engine = self.core.engine
        for s in self.core.table.switches:
            for w in self.rows[s.id]:
                w.setVisible(s.applies(engine))

    def set_engine(self, engine: str) -> None:
        """Switches the engine: its switches show and its profile list, at the profile last used
        with it (its first, the first time). Raises ValueError when it cannot run here."""
        old = self.core.engine
        if engine == old:
            return
        self.core.store.set_picked_profile(old, self.preset.currentData())
        self.core.set_engine(engine)
        presets = self.core.presets
        names = presets.names()
        own = self.core.store.own()
        chosen = self.core.store.picked_profile(engine) or own.loaded_profile or (names[0] if names else None)
        self.preset.blockSignals(True)
        self.preset.clear()
        self.preset.blockSignals(False)
        self.refresh(chosen)
        self.engine_changed.emit()

    def _file_stamp(self):
        try:
            st = self.core.paths.own_settings.stat()
            return st.st_mtime_ns, st.st_size
        except FileNotFoundError:
            return None

    def _poll_files(self) -> None:
        if self._file_stamp() != self._stamp and not any(c.view().isVisible() for c in self.combos.values()):
            self.refresh()

    def refresh(self, profile: str | None = None) -> None:
        values = self.core.store.values()
        self.show_engine()
        for s in self.core.table.switches:
            combo = self.combos[s.id]
            if s.apply == "card":
                fill_card_picker(combo, self.core)
                continue
            if s.free and combo.lineEdit().hasFocus():
                continue  # being typed in
            combo.blockSignals(True)
            combo.clear()
            v = values[s.id]
            for c in s.choices:
                label = c.label + (" (default)" if c.means(s.default) else "")
                combo.addItem(label, c.value)
                if s.apply == "card":
                    tip = f"NATIV64_GPU={self.core.paths.card_name(c.value)}"
                else:
                    tip = f"{s.var or s.id}={c.value}" if c.value else f"{s.var or s.id} not set"
                combo.setItemData(combo.count() - 1, tip, Qt.ItemDataRole.ToolTipRole)
            if s.id == PAD_PREFERENCE:
                rows = picker_rows(self.pad_inventory, self.show_devices.isChecked())
                for pad in rows:
                    combo.addItem(pad.label, pad.key)
                    combo.model().item(combo.count() - 1).setEnabled(pad.usable)
                auto = next((p for p in rows if p.automatic), None)
                if auto:
                    combo.setItemText(0, f"Automatic: {auto.label}")
                if v and combo.findData(v) < 0:
                    combo.addItem("Saved controller (not in this list)", v)
                combo.setCurrentIndex(combo.findData(v))
                combo.blockSignals(False)
                continue
            if s.var == core_mod.DLSSNR_VAR:
                # "Not set" names the file the runner finds itself.
                combo.setItemText(0, core_mod.dlssnr_label(self.core.vkx_dlssnr()))
            chosen = s.choice_for(v)
            if chosen is None and s.free:
                combo.setCurrentIndex(-1)
                combo.setEditText(v)
            elif chosen is None:
                combo.addItem(f"Other: {v}", v)
                combo.setCurrentIndex(combo.count() - 1)
            else:
                combo.setCurrentIndex(s.choices.index(chosen))
            combo.blockSignals(False)
        if not self.extra.hasFocus():
            self.extra.setText(self.core.store.extra())
        self.fill_presets(profile if isinstance(profile, str) else None)
        self._stamp = self._file_stamp()
        self.update_diff()

    BUILTIN = " (built-in)"

    def fill_presets(self, chosen: str | None = None) -> None:
        """The user's presets and the built-in profiles, the built-ins marked. Each item's data
        is its name."""
        presets = self.core.presets
        names = presets.names()
        cur = chosen or self.preset.currentData() or self.core.store.own().loaded_profile
        self.preset.blockSignals(True)
        self.preset.clear()
        for name in names:
            if presets.is_builtin(name):
                p = presets.profiles()[name]
                self.preset.addItem(name + self.BUILTIN, name)
                tip = "Built-in profile: it cannot be deleted."
                if p.played:
                    tip += " Played."
                if p.about:
                    tip = f"{p.about}\n{tip}"
            else:
                self.preset.addItem(name, name)
                tip = "Your preset" + (", in place of the built-in profile of this name"
                                       if name in presets.profiles() else "")
            self.preset.setItemData(self.preset.count() - 1, tip, Qt.ItemDataRole.ToolTipRole)
        if cur in names:
            self.preset.setCurrentIndex(names.index(cur))
        self.preset.blockSignals(False)
        self.profile_list.setText(f"Profiles of the {ENGINE_LABELS[self.core.engine]} engine")
        self._preset_buttons()

    def _preset_buttons(self) -> None:
        name = self.preset.currentData()
        builtin = self.core.presets.is_builtin(name)
        self.profile_about.setText(self.core.presets.profiles()[name].about if builtin else "")
        self.load_btn.setEnabled(bool(name))
        self.del_btn.setEnabled(bool(name) and not builtin)
        self.rename_btn.setEnabled(bool(name) and not builtin)
        self.export_btn.setEnabled(bool(name))
        self.preset_changed.emit()

    def update_diff(self) -> None:
        c = self.core.compose()
        # Match the runner after inherited variables and the extra line. Keep the
        # stored scale choice so switching back to TAA2 restores it.
        env = c.environ(os.environ)
        provider = env.get("LARP_UPSCALER", "off").strip().lower()
        self.combos["LARP_NATIVE_RENDER"].setEnabled(provider in {"off", "0"})
        for section, show in [("DLSS options", provider in {"dlss", "1"}),
                              ("FSR options", provider in {"fsr", "fsr4", "2"}),
                              ("Ultrawide", env.get("LARP_RESOLUTION") in
                               {"2560x1080", "3440x1440", "5120x1440"})]:
            self.graphics_sections[section].setVisible(show)
        # A section with no switch of the engine in use is hidden too.
        engine = self.core.engine
        for box, switches in self.section_boxes:
            if not any(s.applies(engine) for s in switches):
                box.setVisible(False)
            elif box not in self.graphics_sections.values():
                box.setVisible(True)
        self.errors.setText("\n".join(c.errors))
        self.errors.setVisible(bool(c.errors))
        lines = [f"error: {e}" for e in c.errors] + [f"note: {n}" for n in c.notes]
        diffs = self.core.differences(c)
        lines += diffs or ["nothing: the next run uses the defaults"]
        self.diff.setPlainText("\n".join(lines))
        self.changed.emit()

    def _picked(self, sid: str) -> None:
        combo = self.combos[sid]
        if sid == PAD_PREFERENCE and not combo.model().item(combo.currentIndex()).isEnabled():
            self.refresh()
            return
        value = combo.currentData()
        self.core.store.set_many({sid: value})
        self._stamp = self._file_stamp()
        self.update_diff()

    def _typed(self, sid: str) -> None:
        combo = self.combos[sid]
        edit = combo.lineEdit()
        if not edit.isModified():
            return
        edit.setModified(False)
        value = edit.text().strip()
        for i in range(combo.count()):
            if combo.itemText(i) == value:
                value = combo.itemData(i)  # a choice's label, as shown: its value
                break
        # no item stays current for a typed value, so picking one from the list afterwards
        # is a change
        s = self.core.table.by_id(sid)
        chosen = s.choice_for(value)
        combo.blockSignals(True)
        combo.setCurrentIndex(-1 if chosen is None else s.choices.index(chosen))
        combo.setEditText(value if chosen is None else combo.currentText())
        combo.blockSignals(False)
        self.core.store.set(sid, value)
        self._stamp = self._file_stamp()
        self.update_diff()

    def _extra_done(self) -> None:
        if not self.extra.isModified():
            return
        self.extra.setModified(False)
        text = self.extra.text().strip()
        if text != self.core.store.extra():
            self.core.store.set_many({}, extra=text)
            self._stamp = self._file_stamp()
            self.update_diff()

    def _defaults(self) -> None:
        self.core.store.defaults(self.core.engine)
        self.extra.setText("")
        self.refresh()

    def _save_preset(self) -> None:
        self._extra_done()
        name, ok = QtWidgets.QInputDialog.getText(self, "Save preset", "Name of the preset:",
                                                  text=self.preset.currentData() or "")
        name = name.strip()
        if ok and name:
            presets = self.core.presets
            if presets.is_builtin(name):
                question = (f"'{name}' is a built-in profile. Save your own preset under this name? "
                            "It takes the built-in's place in the list until you delete it.")
            elif name in presets.user():
                question = f"Replace the preset '{name}'?"
            else:
                question = None
            if question and QtWidgets.QMessageBox.question(self, "Save preset", question) \
                    != QtWidgets.QMessageBox.StandardButton.Yes:
                return
            presets.save(name, self.core.store.snapshot(self.core.engine))
            self.refresh()
            self.fill_presets(name)

    def _load_preset(self) -> None:
        name = self.preset.currentData()
        if name:
            self.core.load_preset(name)
            self.extra.setText(self.core.store.extra())
            self.refresh()

    def _delete_preset(self) -> None:
        name = self.preset.currentData()
        if not name or self.core.presets.is_builtin(name):
            return
        after = " The built-in profile of this name comes back." if name in self.core.presets.profiles() else ""
        if QtWidgets.QMessageBox.question(self, "Delete preset", f"Delete the preset '{name}'?{after}") \
                == QtWidgets.QMessageBox.StandardButton.Yes:
            self.core.presets.delete(name)
            self.core.store.forget_profile(name, self.core.engine)
            self.refresh()

    def _rename_preset(self) -> None:
        name = self.preset.currentData()
        if not name or self.core.presets.is_builtin(name):
            return
        new, ok = QtWidgets.QInputDialog.getText(self, "Rename preset", "New name:", text=name)
        if ok and new.strip() and new.strip() != name:
            try:
                self.core.presets.rename(name, new)
            except ValueError as e:
                QtWidgets.QMessageBox.warning(self, "Rename preset", str(e))
                return
            own = self.core.store.own()
            if own.loaded_profile == name:
                self.core.store.apply_snapshot(self.core.presets.get(new.strip()), profile=new.strip(),
                                               engine=self.core.engine)
            self.refresh(new.strip())

    def _export_preset(self) -> None:
        name = self.preset.currentData()
        if not name:
            return
        path, _ = QtWidgets.QFileDialog.getSaveFileName(self, "Export profile", f"{name}.json",
                                                        "Profiles (*.json)")
        if path:
            try:
                self.core.presets.export_to(name, Path(path))
            except (OSError, KeyError) as e:
                QtWidgets.QMessageBox.warning(self, "Export profile", str(e))

    def _import_preset(self) -> None:
        path, _ = QtWidgets.QFileDialog.getOpenFileName(self, "Import profile", "", "Profiles (*.json)")
        if path:
            self.import_profile(Path(path))

    def import_profile(self, path: Path) -> str | None:
        """Adds an exported profile to the engine's list; another engine's is refused, said in a
        message box. Returns the name it got."""
        try:
            name = self.core.presets.import_from(path)
        except ValueError as e:
            QtWidgets.QMessageBox.warning(self, "Import profile", str(e))
            return None
        self.refresh(name)
        return name


# Run


class LogTail:
    """Follows a growing log: its last lines and its latest frame-rate line."""

    def __init__(self, path: Path):
        self.path = path
        self.offset = None
        self.rest = b""
        self.lines: deque[str] = deque(maxlen=TAIL_LINES)
        self.fps: str | None = None

    def poll(self) -> bool:
        try:
            size = self.path.stat().st_size
        except FileNotFoundError:
            return False
        if self.offset is None or size < self.offset:
            self.offset = max(0, size - TAIL_START)
            self.rest = b""
            skip_partial = self.offset > 0
        else:
            skip_partial = False
        if size - self.offset > TAIL_MOST:
            self.offset = size - TAIL_START
            self.rest, skip_partial = b"", True
        if size == self.offset:
            return False
        with open(self.path, "rb") as f:
            f.seek(self.offset)
            data = f.read(size - self.offset)
        self.offset += len(data)
        parts = (self.rest + data).split(b"\n")
        self.rest = parts.pop()
        if skip_partial and parts:
            parts.pop(0)
        for raw in parts:
            if b" fps, " in raw:
                fl = history.frame_line(raw)
                if fl:
                    d = f", {fl[2]} draws/frame" if fl[2] is not None else ""
                    self.fps = f"{fl[0]:.1f} fps, {fl[1]:.1f} ms/frame{d}"
            self.lines.append(raw.decode("utf-8", "replace")[:400])
        return True


class PlayProfileRow(QtWidgets.QGridLayout):
    def __init__(self, settings: SettingsPage):
        super().__init__()
        self.settings = settings
        self.preset = QtWidgets.QComboBox()
        self.preset.setAccessibleName("Profile")
        # User preset names have no length limit. Keep the player window compact.
        self.preset.setSizeAdjustPolicy(QtWidgets.QComboBox.SizeAdjustPolicy.AdjustToMinimumContentsLengthWithIcon)
        self.preset.setMinimumContentsLength(24)
        self.preset.setModel(settings.preset.model())
        self.preset.currentIndexChanged.connect(settings.preset.setCurrentIndex)
        self.load_btn = QtWidgets.QPushButton("Load")
        self.load_btn.clicked.connect(settings._load_preset)
        self.about = Label()
        self.about.setWordWrap(True)
        self.current = Label()
        self.current.setTextFormat(Qt.TextFormat.PlainText)
        self.warning = StatusLabel()
        # The engine: larp, or vkx (experimental) where the runner has it and an NVIDIA card is in.
        self.engine = QtWidgets.QComboBox()
        self.engine.setAccessibleName("Engine")
        for e in ENGINES:
            self.engine.addItem(ENGINE_LABELS[e], e)
        self.engine.activated.connect(self._engine_picked)
        self.engine_note = Label()
        self.engine_note.setWordWrap(True)
        self.engine_note.setTextFormat(Qt.TextFormat.PlainText)
        self.engine_note.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
        self.run_up = False
        self.addWidget(Label("Engine"), 0, 0)
        self.addWidget(self.engine, 0, 1)
        self.addWidget(self.engine_note, 0, 2, 1, 3)
        self.addWidget(Label("Profile"), 1, 0)
        self.addWidget(self.preset, 1, 1)
        self.addWidget(self.load_btn, 1, 2)
        self.addWidget(self.warning, 1, 3)
        self.setColumnStretch(3, 1)
        self.addWidget(self.current, 1, 4)
        self.addWidget(self.about, 2, 0, 1, 5)
        settings.preset_changed.connect(self.refresh)
        settings.changed.connect(self.refresh)
        settings.engine_changed.connect(self.refresh)
        self.refresh()

    def _engine_picked(self, _index: int) -> None:
        engine = self.engine.currentData()
        try:
            self.settings.set_engine(engine)
        except ValueError as e:
            self.engine_note.setText(str(e))
        self.refresh()

    def set_run_up(self, up: bool) -> None:
        """The engine stays as it is while a run is up."""
        if up != self.run_up:
            self.run_up = up
            self.refresh()

    def refresh_engine(self) -> None:
        core = self.settings.core
        notes = []
        for i, e in enumerate(ENGINES):
            ok, why = core.engine_available(e)
            item = self.engine.model().item(i)
            item.setEnabled(ok)
            item.setToolTip("" if ok else f"{ENGINE_LABELS[e]}: {why}")
            if not ok:
                notes.append(f"{ENGINE_LABELS[e]}: {why}")
        with QtCore.QSignalBlocker(self.engine):
            self.engine.setCurrentIndex(ENGINES.index(core.engine))
        self.engine.setEnabled(not self.run_up)
        if self.run_up:
            notes.insert(0, "The engine can change when the run has ended.")
        note = core.engine_note()
        if core.engine == "vkx" and (nr := core.vkx_dlssnr_note(core.store.values())):
            notes.append(nr)
        self.engine_note.setText(note or "\n".join(notes))

    def refresh(self) -> None:
        settings = self.settings
        self.refresh_engine()
        self.preset.setCurrentIndex(settings.preset.currentIndex())
        name = self.preset.currentData()
        self.load_btn.setEnabled(bool(name))
        about = settings.profile_about.text() or ("Your saved settings." if name else "")
        first, stop, _ = about.partition(". ")
        self.about.setText(first + stop.rstrip())
        own = settings.core.store.own()
        active = f"Current: {own.loaded_profile or 'Custom'}"
        self.current.setToolTip(active)
        self.current.setText(self.current.fontMetrics().elidedText(active, Qt.TextElideMode.ElideRight,
                                                                   self.preset.sizeHint().width()))
        card = own.values.get("card", settings.core.table.by_id("card").default)
        target = settings.core.presets.get(name).get("values", {}).get("card") if name else None
        if settings.core.engine != "larp":
            target = None  # the card is larp's setting
        mismatch = target in ("amd", "nvidia") and target != card
        self.warning.setText(f"Load switches {card.upper()} to {target.upper()}." if mismatch else "")


# The Play page's first line before any run, by engine: vkx has no prepare.
FIRST_RUN = {"larp": "First run? Prepare the shaders before you play to shorten startup.",
             "vkx": "First run with vkx? Prepare builds the shaders before you play, so the game loads in about a minute."}


class RunPage(QtWidgets.QWidget):
    def __init__(self, core: Core, settings: SettingsPage):
        super().__init__()
        self.core = core
        form = QtWidgets.QFormLayout()
        self.state = Label("No run")
        self.elapsed = Label("")
        self.fps = Label("")
        self.folder = Label("")
        self.folder.setWordWrap(True)
        self.folder.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self.result = Label("")
        self.result.setWordWrap(True)
        self.result.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        for name, w in (("State", self.state), ("Elapsed", self.elapsed), ("Frame rate", self.fps),
                        ("Run folder", self.folder), ("Result", self.result)):
            form.addRow(f"<b>{name}</b>", w)
        self.hint = Label("")
        self.hint.setWordWrap(True)
        self.hint.setStyleSheet(f"color: {theme.ORANGE}")
        self.hint.setVisible(False)
        self.log = TextView()
        self.log.setReadOnly(True)
        self.log.setFont(fixed_font())
        self.log.setLineWrapMode(QtWidgets.QPlainTextEdit.LineWrapMode.NoWrap)
        self.log.setPlaceholderText("The last lines of the run's title.log show here while a run is up.")
        self.open_btn = QtWidgets.QPushButton("Open run folder")
        self.open_btn.setEnabled(False)
        self.folder_path = ""  # the real path; the label shows it masked
        self.open_btn.clicked.connect(lambda: self.folder_path and open_path(Path(self.folder_path)))
        self.badges = {}
        self.game = Label()
        self.card = QtWidgets.QComboBox()
        self.card_note = Label()
        self.use_auto = QtWidgets.QPushButton()
        self.shaders = Label()
        self.controller = Label()
        for label in (self.game, self.card_note, self.shaders, self.controller):
            label.setWordWrap(True)
            label.setTextFormat(Qt.TextFormat.PlainText)
        self.recheck = QtWidgets.QPushButton("Check folder again")
        self.choose = QtWidgets.QPushButton("Choose game folder…")
        self.shader_details = QtWidgets.QToolButton()
        self.shader_details.setText("Shader details…")
        self.shader_details.setToolTip(prep.SKIP_HINT)
        self.shader_details.setPopupMode(QtWidgets.QToolButton.ToolButtonPopupMode.MenuButtonPopup)
        menu = QtWidgets.QMenu(self.shader_details)
        self.open_prepare = menu.addAction("Open Prepare")
        self.rebuild = menu.addAction("Delete shader cache and prepare again…")
        self.shader_details.setMenu(menu)
        self.detect = QtWidgets.QPushButton("Detect controllers")
        for title in ("Game files", "Graphics card", "Shaders", "Controller"):
            badge = StatusLabel()
            badge.setAlignment(Qt.AlignmentFlag.AlignCenter)
            self.badges[title] = badge
        self.card.setMaximumWidth(360)
        self.card.setMinimumWidth(220)
        ready = theme.ListCard()
        ready.add_row("Game files", self.game, self.badges["Game files"], self.choose, self.recheck)
        ready.add_row("Graphics card", self.card_note, self.badges["Graphics card"], self.card, self.use_auto)
        ready.add_row("Shaders", self.shaders, self.badges["Shaders"], self.shader_details)
        ready.add_row("Controller", self.controller, self.badges["Controller"], self.detect)

        # The hero card: what happens next, with Play and Stop (MainWindow puts them in `actions`).
        hero = theme.Card()
        hero_lay = QtWidgets.QHBoxLayout(hero)
        hero_lay.setContentsMargins(26, 20, 22, 20)
        hero_lay.setSpacing(16)
        words = QtWidgets.QVBoxLayout()
        words.setSpacing(4)
        self.headline = theme.label("Ready to play", "heroTitle")
        self.summary = Label(FIRST_RUN["larp"])
        self.summary.setObjectName("subtitle")
        self.summary.setWordWrap(True)
        words.addWidget(self.headline)
        words.addWidget(self.summary)
        hero_lay.addLayout(words, 1)
        self.actions = QtWidgets.QHBoxLayout()
        self.actions.setSpacing(10)
        hero_lay.addLayout(self.actions)

        profile_card = theme.Card()
        self.profiles = PlayProfileRow(settings)
        self.profiles.setContentsMargins(18, 14, 18, 14)
        self.profiles.setHorizontalSpacing(10)
        profile_card.setLayout(self.profiles)

        # The report card: one zip with a run's logs for a bug report.
        report = theme.Card("danger")
        rl = QtWidgets.QHBoxLayout(report)
        rl.setContentsMargins(22, 16, 22, 16)
        rl.setSpacing(18)
        rl.addWidget(theme.label("\u26a0", "dangerIcon"), 0, Qt.AlignmentFlag.AlignTop)
        rtext = QtWidgets.QVBoxLayout()
        rtext.setSpacing(4)
        rtext.addWidget(theme.label("Game crashed or won't start?", "dangerTitle"))
        rtext.addWidget(theme.label("Zip the logs of the latest run into one file, with your user name masked "
                                    "and no saves, and attach it to an issue on the project page.", wrap=True))
        self.zip_result = Label("")
        self.zip_result.setObjectName("subtitle")
        self.zip_result.setWordWrap(True)
        self.zip_result.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self.zip_result.setVisible(False)
        rtext.addWidget(self.zip_result)
        rl.addLayout(rtext, 1)
        self.zip_btn = QtWidgets.QPushButton("Zip logs for a report")
        self.zip_btn.setObjectName("dangerButton")
        self.zip_btn.clicked.connect(self.zip_logs)
        rl.addWidget(self.zip_btn, 0, Qt.AlignmentFlag.AlignVCenter)

        panel = QtWidgets.QWidget()
        lay = QtWidgets.QVBoxLayout(panel)
        lay.setContentsMargins(28, 22, 28, 22)
        lay.setSpacing(12)
        lay.addWidget(hero)
        lay.addWidget(self.hint)
        lay.addWidget(profile_card)
        heading = QtWidgets.QHBoxLayout()
        heading.addWidget(theme.label("Ready to play?", "heading"), 1)
        self.more = QtWidgets.QPushButton("More settings…")
        heading.addWidget(self.more)
        lay.addLayout(heading)
        lay.addWidget(ready)
        details = QtWidgets.QGroupBox("Run")
        details.setLayout(form)
        lay.addWidget(details)
        details.setVisible(False)  # paths and the command line: the log and Advanced carry them
        lay.addWidget(report)
        row = QtWidgets.QHBoxLayout()
        row.addWidget(theme.label("Log", "heading"), 1)
        self.log_toggle = QtWidgets.QPushButton()
        self.pending_log = None
        self.log_toggle.setCheckable(True)
        self.log_toggle.toggled.connect(self.show_log)
        self.log.setMinimumHeight(240)
        self.log_toggle.setChecked(False)
        self.show_log(False)
        row.addWidget(self.log_toggle)
        row.addWidget(self.open_btn)
        lay.addLayout(row)
        lay.addWidget(self.log, 1)
        lay.addStretch()
        scroll = QtWidgets.QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QtWidgets.QFrame.Shape.NoFrame)
        scroll.setWidget(panel)
        outer = QtWidgets.QVBoxLayout(self)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.addWidget(scroll)
        self.setProperty("ownMargins", True)

    def zip_logs(self) -> None:
        try:
            dest, put = ziplogs.write(self.core.paths)
        except ziplogs.ZipError:
            self.zip_result.setText("No run yet, so there are no logs to zip. Press Play first.")
        except OSError as e:
            self.zip_result.setText(f"Could not write the zip: {e}")
        else:
            kb = (dest.stat().st_size + 1023) // 1024
            self.zip_result.setText(f"Saved {dest} ({kb} KB, {len(put)} files).")
            self.folder_path = str(dest.parent)
            self.open_btn.setEnabled(True)
        self.zip_result.setVisible(True)

    def show_shaders(self, state: str, folder_ready: bool, progress: str | None, stamp: dict[str, str],
                     cache_note: str = "") -> None:
        """`cache_note`: under vkx, what its pipeline cache holds."""
        if progress is not None:
            badge, text = "busy", progress
        elif not folder_ready:
            badge, text = "later", "Needs the game folder first."
        else:
            badge, text = {
                "ready": ("ok", "Prepared for this card."),
                "never": ("to do", "Not prepared yet. Use Prepare before the first run."),
                "earlier-build": ("update", "Prepared for an earlier version. Prepare again to update the cache."),
                "other-card": ("check", prep.HINT_CARD),
                "missing-binary": ("missing", "The runner is missing."),
            }[state]
            if state == "ready" and stamp.get("base") == "vkx":
                text += f" {stamp.get('pipelines_failed', '0')} failed."
                if prep.has_shader_failures(stamp):
                    badge = "check"
            elif state == "ready":
                text += " " + prep.shader_outcomes(stamp) + "."
                if prep.has_shader_failures(stamp):
                    badge = "check"
            if cache_note:
                text += " " + cache_note
        self.badges["Shaders"].setText(badge)
        self.shaders.setText(text)

    def show_log(self, show: bool) -> None:
        self.log_toggle.setText("Hide log" if show else "Show log")
        self.log.setVisible(show)
        if show and self.pending_log is not None:
            tail = LogTail(self.pending_log)
            if tail.poll():
                self.log.setPlainText("\n".join(tail.lines))
            self.pending_log = None



# Prepare


class PreparePage(QtWidgets.QWidget):
    ABOUT = {"larp": "Prepare translates shaders without starting the game. Pipelines are built during play.",
             "vkx": "Prepare builds the game's shaders into vkx's pipeline cache without starting the game, "
                    "so the game loads without building them."}

    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        self._seen = None
        self.progress_state = prep.Progress()
        self.about = about = Label(self.ABOUT["larp"])
        about.setWordWrap(True)
        self.last = Label("")
        self.last.setWordWrap(True)
        self.last.setToolTip(prep.SKIP_HINT)
        self.last.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        form = QtWidgets.QFormLayout()
        form.addRow("<b>Last prepare</b>", self.last)
        self.why = Label("")
        self.why.setWordWrap(True)
        self.why.setStyleSheet(f"color: {theme.ORANGE}")
        self.bar = QtWidgets.QProgressBar()
        self.bar.setRange(0, 1000)
        self.bar.setValue(0)
        self.bar.setFormat("")
        self.status = Label("No prepare has run from here yet.")
        self.status.setWordWrap(True)
        self.status.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self.status.setToolTip(prep.SKIP_HINT)
        self.log = TextView()
        self.log.setReadOnly(True)
        self.log.setFont(fixed_font())
        self.log.setLineWrapMode(QtWidgets.QPlainTextEdit.LineWrapMode.NoWrap)
        self.log.setPlaceholderText("The last lines of the prepare show here.")
        self.start_btn = QtWidgets.QPushButton("Prepare")
        f = self.start_btn.font()
        f.setBold(True)
        self.start_btn.setFont(f)
        self.start_btn.setMinimumWidth(120)
        self.rebuild = QtWidgets.QPushButton("Delete shader cache and prepare again…")
        self.stop_btn = QtWidgets.QPushButton("Stop")
        bar = QtWidgets.QHBoxLayout()
        bar.addWidget(self.why, 1)
        bar.addWidget(self.rebuild)
        bar.addWidget(self.stop_btn)
        bar.addWidget(self.start_btn)
        lay = QtWidgets.QVBoxLayout(self)
        lay.addWidget(about)
        lay.addLayout(form)
        lay.addWidget(self.bar)
        lay.addWidget(self.status)
        lay.addWidget(Label("<b>Last lines</b>"))
        lay.addWidget(self.log, 1)
        self.tip = tip = Label("Clear the shader cache only if a driver update or crash left it unusable. "
                               "Normal updates rebuild what changed.")
        tip.setWordWrap(True)
        lay.addWidget(tip)
        lay.addLayout(bar)
        self.show_stamp()

    def show_stamp(self) -> None:
        self.stamp = st = prep.read_stamp(self.core.preparer.stamp)
        self.last.setStyleSheet(f"color: {theme.ORANGE}" if prep.has_shader_failures(st) else "")
        try:
            finished = float(st.get("finished", "0"))
            at = when(finished) if finished > 0 else None
        except (ValueError, OverflowError, OSError):
            at = None
        if at is None:
            self.last.setText("never")
            return
        if self.core.preparer.other_card():
            stale = " (for another card than the chosen one)"
        elif self.core.preparer.unprepared():
            stale = " (for another build than the current one)"
        else:
            stale = ""
        self.last.setText(f"{at}{stale}: {prep.stamp_outcome(st)}")

    def follow(self) -> bool:
        """Reads the prepare's log again if it changed; whether it did."""
        log = self.core.preparer.log
        try:
            st = log.stat()
            seen = (st.st_mtime_ns, st.st_size)
        except FileNotFoundError:
            return False
        if seen == self._seen:
            return False
        self._seen = seen
        self.progress_state = prep.read_progress(log)
        text = log.read_text(encoding="utf-8", errors="replace")
        lines = [line for line in text.splitlines() if not prep.NOISE.match(line)]
        self.log.setPlainText("\n".join(lines[-TAIL_LINES:]))
        self.log.verticalScrollBar().setValue(self.log.verticalScrollBar().maximum())
        p = self.progress_state
        self.bar.setValue(int(1000 * p.fraction()))
        self.bar.setFormat(f"{p.step} %p%" if p.step else "")
        failed = (prep.has_shader_failures(p.summary) if p.end else
                  p.step == "shaders" and prep.has_shader_failures(p.counts, ""))
        self.status.setStyleSheet(f"color: {theme.ORANGE}" if failed else "")
        self.status.setText(p.status())
        return True

    def update_state(self, preparing: bool, run_up: bool) -> None:
        self.start_btn.setEnabled(not preparing and not run_up)
        self.stop_btn.setEnabled(preparing)
        if run_up:
            self.why.setText("A run is up: Prepare is off until it ends.")
        elif preparing:
            self.why.setText("A prepare is running: Play is off until it ends.")
        else:
            self.why.setText("")


# History


class HistoryPage(QtWidgets.QWidget):
    latest = Signal(object)
    COLUMNS = ["Run", "Start", "Length", "Exit", "Front end fps", "World fps", "World min",
               "World p25", "World p75", "Save", "Differs from defaults"]

    def __init__(self, core: Core, bridge: Bridge, running_dir):
        super().__init__()
        self.core = core
        self.bridge = bridge
        self.running_dir = running_dir
        self.generation = 0
        self.loading = False
        self.table = QtWidgets.QTableWidget(0, len(self.COLUMNS))
        self.table.setHorizontalHeaderLabels(self.COLUMNS)
        self.table.setSelectionBehavior(QtWidgets.QAbstractItemView.SelectionBehavior.SelectRows)
        self.table.setSelectionMode(QtWidgets.QAbstractItemView.SelectionMode.SingleSelection)
        self.table.setEditTriggers(QtWidgets.QAbstractItemView.EditTrigger.NoEditTriggers)
        self.table.verticalHeader().setVisible(False)
        self.table.horizontalHeader().setStretchLastSection(True)
        self.table.setWordWrap(False)
        self.status = Label("")
        self.status.setWordWrap(True)
        self.refresh_btn = QtWidgets.QPushButton("Refresh")
        self.open_btn = QtWidgets.QPushButton("Open run folder")
        self.frames_btn = QtWidgets.QPushButton("Open frames folder")
        self.refresh_btn.clicked.connect(self.reload)
        self.open_btn.clicked.connect(lambda: self._open(""))
        self.frames_btn.clicked.connect(lambda: self._open("frames"))
        self.table.itemSelectionChanged.connect(self._selection)
        bar = QtWidgets.QHBoxLayout()
        bar.addWidget(self.status, 1)
        for b in (self.refresh_btn, self.open_btn, self.frames_btn):
            bar.addWidget(b)
        lay = QtWidgets.QVBoxLayout(self)
        lay.addWidget(self.table, 1)
        lay.addLayout(bar)
        bridge.history_row.connect(self._row)
        bridge.history_done.connect(self._done)
        self._selection()

    def reload(self) -> None:
        self.generation += 1
        gen = self.generation
        self.table.setRowCount(0)
        self.status.setText("Reading run logs…")
        self.loading = True
        running = self.running_dir()

        def work():
            try:
                history.load_all(self.core.paths.state, self.core.cache, running,
                                 each=lambda r: self.bridge.history_row.emit(gen, r))
            finally:
                self.bridge.history_done.emit(gen)
        run_in_thread(work)

    def _row(self, gen: int, r: history.Run) -> None:
        if gen != self.generation:
            return
        s = r.summary
        w, f = s.get("world") or {}, s.get("front") or {}
        num = lambda d, k: f"{d[k]:.1f}" if k in d else ""  # noqa: E731
        if r.differs is None:
            diff, tip = "unknown (no run.env)", ""
        else:
            diff = "; ".join(d.split("    [")[0] for d in r.differs) or "nothing"
            tip = "\n".join(r.differs)
        cells = [r.name, time.strftime("%Y-%m-%d %H:%M", time.localtime(r.start)), history.fmt_length(r.length),
                 "running" if r.running else ("" if r.exit is None else str(r.exit)),
                 num(f, "median"), num(w, "median"), num(w, "min"), num(w, "p25"), num(w, "p75"),
                 "yes" if s.get("saves") else "no", diff]
        row = self.table.rowCount()
        if row == 0:
            self.latest.emit(r)
        self.table.insertRow(row)
        for col, text in enumerate(cells):
            item = QtWidgets.QTableWidgetItem(mask_user(text))
            if 2 <= col <= 8:
                item.setTextAlignment(Qt.AlignmentFlag.AlignRight | Qt.AlignmentFlag.AlignVCenter)
            if col == 10 and tip:
                item.setToolTip(mask_user(tip))
            if col == 0:
                item.setData(Qt.ItemDataRole.UserRole, str(r.dir))
                item.setToolTip(mask_user(str(r.dir)))
            self.table.setItem(row, col, item)

    def _done(self, gen: int) -> None:
        if gen != self.generation:
            return
        self.loading = False
        self.table.resizeColumnsToContents()
        self.status.setText(f"{self.table.rowCount()} runs in {self.core.paths.state}")

    def _selected(self) -> Path | None:
        rows = self.table.selectionModel().selectedRows()
        if not rows:
            return None
        return Path(self.table.item(rows[0].row(), 0).data(Qt.ItemDataRole.UserRole))

    def _selection(self) -> None:
        d = self._selected()
        self.open_btn.setEnabled(d is not None)
        self.frames_btn.setEnabled(d is not None and (d / "frames").is_dir())

    def _open(self, sub: str) -> None:
        d = self._selected()
        if d:
            open_path(d / sub if sub else d)


# Saves


class SavesPage(QtWidgets.QWidget):
    def __init__(self, core: Core, run_up):
        super().__init__()
        self.core = core
        self.run_up = run_up
        self.where = Label()
        self.where.setTextFormat(Qt.TextFormat.PlainText)
        self.where.setWordWrap(True)
        self.where.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self.files = QtWidgets.QTreeWidget()
        self.files.setHeaderLabels(["Name", "Size", "Modified"])
        self.files.setRootIsDecorated(False)
        self.backups = QtWidgets.QTreeWidget()
        self.backups.setHeaderLabels(["Backup", "Size", "Made"])
        self.backups.setRootIsDecorated(False)
        self.backups.itemSelectionChanged.connect(self._selection)
        self.status = Label("")
        self.status.setWordWrap(True)
        self.backup_btn = QtWidgets.QPushButton("Back up now")
        self.restore_btn = QtWidgets.QPushButton("Restore chosen backup…")
        self.import_btn = QtWidgets.QPushButton("Import from larp (Wine/Windows)…")
        self.import_btn.clicked.connect(self._import_saves)
        self.open_btn = QtWidgets.QPushButton("Open save folder")
        self.refresh_btn = QtWidgets.QPushButton("Refresh")
        self.backup_btn.clicked.connect(self._backup)
        self.restore_btn.clicked.connect(self._restore)
        self.open_btn.clicked.connect(self._open)
        self.refresh_btn.clicked.connect(self.refresh)
        split = QtWidgets.QSplitter(Qt.Orientation.Vertical)
        for title, w in (("What is in the save folder", self.files), ("Backups", self.backups)):
            box = QtWidgets.QWidget()
            bl = QtWidgets.QVBoxLayout(box)
            bl.setContentsMargins(0, 0, 0, 0)
            bl.addWidget(Label(f"<b>{title}</b>"))
            bl.addWidget(w)
            split.addWidget(box)
        # Two rows of buttons under the status line: one row for all five set the window's
        # minimum width, and a window opened narrower than that (KDE at 140%) cut their text.
        bar = QtWidgets.QGridLayout()
        bar.setColumnStretch(0, 1)
        bar.addWidget(self.status, 0, 0, 2, 1)
        for row, buttons in enumerate(((self.refresh_btn, self.open_btn, self.import_btn),
                                       (self.backup_btn, self.restore_btn))):
            line = QtWidgets.QHBoxLayout()
            line.addStretch(1)
            for b in buttons:
                line.addWidget(b)
            bar.addLayout(line, row, 1)
        lay = QtWidgets.QVBoxLayout(self)
        lay.addWidget(self.where)
        lay.addWidget(split, 1)
        lay.addLayout(bar)
        self.refresh()

    def _open(self) -> None:
        try:
            open_path(self.core.save_root())
        except ValueError as e:
            self.status.setText(str(e))

    def refresh(self) -> None:
        self.recovery_notice = ''
        self.files.clear()
        self.backups.clear()
        try:
            root = self.core.save_root()
        except ValueError as e:
            self.where.setText(f"Cannot determine save folder: {e}")
            for b in (self.open_btn, self.backup_btn, self.restore_btn, self.import_btn):
                b.setEnabled(False)
            return
        self.open_btn.setEnabled(True)
        self.import_btn.setEnabled(True)
        self.recovery_notice = saves.recovery_notice(root)
        self.where.setText(f'Save folder: {root}\n{self.recovery_notice}'.rstrip())
        for e in saves.listing(root):
            item = QtWidgets.QTreeWidgetItem([e.path + ("/" if e.is_dir else ""),
                                              "" if e.is_dir else human_size(e.size), when(e.mtime)])
            item.setTextAlignment(1, Qt.AlignmentFlag.AlignRight)
            self.files.addTopLevelItem(item)
        if self.files.topLevelItemCount() == 0:
            self.files.addTopLevelItem(QtWidgets.QTreeWidgetItem(["(empty: the title has not saved yet)"]))
        for path, size, mtime in saves.list_backups(root / saves.BACKUPS):
            item = QtWidgets.QTreeWidgetItem([path.name, human_size(size), when(mtime)])
            item.setData(0, Qt.ItemDataRole.UserRole, str(path))
            item.setTextAlignment(1, Qt.AlignmentFlag.AlignRight)
            self.backups.addTopLevelItem(item)
        for t in (self.files, self.backups):
            t.resizeColumnToContents(0)
            t.resizeColumnToContents(1)
        self.backup_btn.setEnabled(bool(saves.top_items(root)))
        self._selection()

    def _chosen(self) -> Path | None:
        items = self.backups.selectedItems()
        return Path(items[0].data(0, Qt.ItemDataRole.UserRole)) if items else None

    def _selection(self) -> None:
        self.restore_btn.setEnabled(self._chosen() is not None and not self.run_up())

    def _import_saves(self) -> None:
        try:
            dialog = ImportDialog(Importer(self.core), self)
            dialog.exec()
            dialog.deleteLater()
        except (ValueError, RunError, OSError) as e:
            self.status.setText(f"Cannot import saves: {e}")
        self.refresh()

    def _backup(self) -> None:
        try:
            root = self.core.save_root()
            p = saves.backup(root, root / saves.BACKUPS)
            self.status.setText(f"Backed up to {p}")
        except (ValueError, OSError) as e:
            self.status.setText(f"Backup failed: {e}")
        self.refresh()

    def _restore(self) -> None:
        chosen = self._chosen()
        if chosen is None:
            return
        if self.run_up():
            self.status.setText("A run is up: restore only with no run.")
            return
        try:
            root = self.core.save_root()
        except ValueError as e:
            self.status.setText(str(e))
            return
        answer = QtWidgets.QMessageBox.question(
            self, "Restore saves",
            f"Replace the saves in\n{root}\nwith the backup {chosen.name}?\n\n"
            "The saves there now are backed up first.",
            QtWidgets.QMessageBox.StandardButton.Yes | QtWidgets.QMessageBox.StandardButton.Cancel,
            QtWidgets.QMessageBox.StandardButton.Cancel)
        if answer != QtWidgets.QMessageBox.StandardButton.Yes:
            return
        try:
            result = saves.restore(root, root / saves.BACKUPS, chosen, self.run_up)
            message = f"Restored {chosen.name}."
            if result.before:
                message += f" Backup available to Restore: {result.before}. Previous saves kept in {result.retained}."
            if result.notice_warning:
                message += f" {result.notice_warning}"
            self.status.setText(message)
        except (saves.RestoreRefused, ValueError, OSError) as e:
            self.status.setText(f"Restore failed: {e}")
        self.refresh()


# Files


class FilesPage(QtWidgets.QWidget):
    def __init__(self, core: Core, bridge: Bridge):
        super().__init__()
        self.core = core
        self.bridge = bridge
        self.cancel = threading.Event()
        self.busy = False
        self.info = Label()
        self.info.setWordWrap(True)
        self.info.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self.results = QtWidgets.QTreeWidget()
        self.results.setHeaderLabels(["File", "Result", "Detail"])
        self.results.setRootIsDecorated(False)
        self.progress = QtWidgets.QProgressBar()
        self.progress.setRange(0, 1000)
        self.progress.setValue(0)
        self.summary = Label("")
        self.summary.setWordWrap(True)
        self.quick_btn = QtWidgets.QPushButton("Quick check (names and sizes)")
        self.full_btn = QtWidgets.QPushButton("Full check (SHA-256)")
        self.cancel_btn = QtWidgets.QPushButton("Cancel")
        self.cancel_btn.setEnabled(False)
        self.quick_btn.clicked.connect(self._quick)
        self.full_btn.clicked.connect(self._full)
        self.cancel_btn.clicked.connect(self.cancel.set)
        bridge.files_progress.connect(self._progress)
        bridge.files_done.connect(self._done)
        bar = QtWidgets.QHBoxLayout()
        bar.addWidget(self.summary, 1)
        for b in (self.quick_btn, self.full_btn, self.cancel_btn):
            bar.addWidget(b)
        lay = QtWidgets.QVBoxLayout(self)
        lay.addWidget(self.info)
        lay.addWidget(self.results, 1)
        lay.addWidget(self.progress)
        lay.addLayout(bar)
        self.refresh()

    def entries(self):
        path = self.core.paths.checksums
        if not path.is_file():
            return None, []
        return checksums.parse(path)

    def refresh(self) -> None:
        path = self.core.paths.checksums
        entries, errors = self.entries()
        if entries is None:
            self.info.setText(f"No checksum list. Put it at\n{path}\n"
                              "(lines '<sha256> <bytes> <path>', '#' comments; paths relative to the game folder).")
        else:
            total = sum(e.size for e in entries)
            self.info.setText(f"Game folder: {self.core.paths.game}\nList: {path}: {len(entries)} files, "
                              f"{human_size(total)}" + (f"; {len(errors)} lines not read" if errors else ""))
        self.quick_btn.setEnabled(entries is not None and not self.busy)
        self.full_btn.setEnabled(entries is not None and not self.busy)

    def _show(self, results, text: str) -> None:
        self.results.clear()
        bad = [r for r in results if r.status != "ok"]
        for r in bad:
            self.results.addTopLevelItem(QtWidgets.QTreeWidgetItem([r.path, r.status, r.detail]))
        if not bad and results:
            self.results.addTopLevelItem(QtWidgets.QTreeWidgetItem(["(every file checked is as listed)", "ok", ""]))
        self.results.resizeColumnToContents(0)
        self.summary.setText(text)

    def _quick(self) -> None:
        entries, _ = self.entries()
        if entries is None:
            return
        results = checksums.quick(self.core.paths.game, entries)
        self.progress.setValue(1000)
        self._show(results, "Quick check: " + checksums.summary(results, len(entries)))

    def _full(self) -> None:
        entries, _ = self.entries()
        if entries is None:
            return
        self.busy = True
        self.cancel.clear()
        self.cancel_btn.setEnabled(True)
        self.refresh()
        self.progress.setValue(0)
        self.summary.setText("Full check under way (low I/O priority)…")
        last = [0.0]

        def progress(done, total, path):
            now = time.monotonic()
            if now - last[0] > 0.2 or done == total:
                last[0] = now
                self.bridge.files_progress.emit(done >> 20, max(1, total >> 20), path)

        def work():
            try:
                results = checksums.full(self.core.paths.game, entries, progress, self.cancel)
                text = ("Full check cancelled: " if self.cancel.is_set() else "Full check: ") + \
                    checksums.summary(results, len(entries))
            except Exception as e:  # shown, not raised in a thread
                results, text = [], f"Full check failed: {e}"
            self.bridge.files_done.emit(results, text)
        run_in_thread(work)

    def _progress(self, done: int, total: int, path: str) -> None:
        self.progress.setValue(int(1000 * done / total))
        self.summary.setText(f"{done} of {total} MiB: {path}")

    def _done(self, results, text: str) -> None:
        self.busy = False
        self.cancel_btn.setEnabled(False)
        self.refresh()
        self._show(results, text)


# Graphics & VRAM


# The switches the Graphics page controls. They feed both the run's environment and the VRAM
# estimate; the estimate reacts to whatever the user picks here.
GRAPHICS_SWITCHES = ("LARP_RESOLUTION", "LARP_UPSCALER", "LARP_UPSCALER_SCALE",
                     "NATIV64_VKX_TEXTURE_QUALITY", "NATIV64_VKX_BVH_QUALITY",
                     "NATIV64_VKX_SHADOW_QUALITY", "NATIV64_VKX_TERRAIN_QUALITY",
                     "NATIV64_VKX_LOD_SCALE")


class GraphicsPage(QtWidgets.QWidget):
    """Graphics & VRAM: the interactive graphics config plus the live VRAM calculator."""

    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        outer = QtWidgets.QVBoxLayout(self)
        outer.setContentsMargins(24, 20, 24, 16)
        outer.setSpacing(14)
        outer.addStretch(1)

        # The live VRAM calculator: estimate, detected card memory, limit warning.
        self.meter = theme.VramMeter()
        outer.addWidget(self.meter)

        # The graphics config: dense switch rows.
        card = theme.Card()
        cl = QtWidgets.QVBoxLayout(card)
        cl.setContentsMargins(20, 18, 20, 18)
        cl.setSpacing(8)
        cl.addWidget(theme.label("Graphics", "sectionTitle"))
        self.switches: dict[str, theme.MdSwitch] = {}
        self.combos: dict[str, QtWidgets.QComboBox] = {}
        table = core.table
        for sid in GRAPHICS_SWITCHES:
            switch = table.by_id(sid)
            if switch is None:
                continue
            cl.addWidget(self._row(switch))
        outer.addWidget(card)
        outer.addStretch(1)
        self._refresh_estimate()

    def _row(self, switch) -> QtWidgets.QWidget:
        row = QtWidgets.QFrame()
        row.setObjectName("row")
        row.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)
        h = QtWidgets.QHBoxLayout(row)
        h.setContentsMargins(18, 10, 18, 10)
        h.setSpacing(12)
        text = QtWidgets.QVBoxLayout()
        text.setSpacing(2)
        text.addWidget(theme.label(switch.label, "rowTitle", wrap=True))
        text.addWidget(theme.label(switch.description, "rowSubtitle", wrap=True))
        h.addLayout(text, 1)
        # A boolean switch (its choices are only on/off or 0/1) becomes an MD3 toggle.
        on_off = {c.value for c in switch.choices} <= {"on", "off"} or \
            {c.value for c in switch.choices} <= {"0", "1"}
        if on_off:
            truthy = {"on", "1", "true"}
            sw = theme.MdSwitch(switch.default in truthy)
            sw.setChecked(self.core.store.values().get(switch.id, switch.default) in truthy)
            sw.toggled.connect(lambda on, sid=switch.id: (self._toggle(sid, on), self._refresh_estimate()))
            self.switches[switch.id] = sw
            h.addWidget(sw)
        else:
            combo = QtWidgets.QComboBox()
            combo.setObjectName(f"cmb_{switch.id}")
            for c in switch.choices:
                combo.addItem(c.label + (" (default)" if c.means(switch.default) else ""), c.value)
            cur = self.core.store.values().get(switch.id, switch.default)
            combo.setCurrentIndex(max(0, combo.findData(cur)))
            combo.currentIndexChanged.connect(
                lambda _i, sid=switch.id, c=combo: (self._pick(sid, c), self._refresh_estimate()))
            self.combos[switch.id] = combo
            h.addWidget(combo)
        return row

    def _toggle(self, sid: str, on: bool) -> None:
        self.core.store.set(sid, "on" if on else "off")

    def _pick(self, sid: str, combo: QtWidgets.QComboBox) -> None:
        self.core.store.set(sid, combo.currentData())

    def refresh_values(self) -> None:
        """Re-reads every control from the store (after a preset load or a reset)."""
        values = self.core.store.values()
        truthy = {"on", "1", "true"}
        for sid, sw in self.switches.items():
            sw.setChecked(values.get(sid, "") in truthy)
        for sid, combo in self.combos.items():
            combo.setCurrentIndex(max(0, combo.findData(values.get(sid, ""))))
        self._refresh_estimate()

    def _refresh_estimate(self) -> None:
        values = self.core.store.values()
        estimate = vram.estimate_gb(values, self.core.engine)
        available = vram.available_gb(self.core.paths, self.core.store.values().get("card", ""))
        warn = vram.warning(estimate, available)
        self.meter.set_estimate(estimate, available, warn)


# Wrapper & diagnostics


class ConsolePage(QtWidgets.QWidget):
    """Wrapper & diagnostics: the live launch log with the error filter, plus the composed
    environment summary and the wrapper parameters."""

    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        outer = QtWidgets.QVBoxLayout(self)
        outer.setContentsMargins(24, 20, 24, 16)
        outer.setSpacing(14)
        outer.addStretch(1)

        # The live console.
        card = theme.Card()
        cl = QtWidgets.QVBoxLayout(card)
        cl.setContentsMargins(20, 18, 20, 18)
        cl.setSpacing(10)
        cl.addWidget(theme.label("Live launch log", "sectionTitle"))
        self.filter = QtWidgets.QCheckBox("Show only errors and warnings")
        self.filter.setObjectName("errorFilter")
        self.log = TextView()
        self.log.setMinimumHeight(260)
        self.log.setLineWrapMode(QtWidgets.QPlainTextEdit.LineWrapMode.NoWrap)
        cl.addWidget(self.log)
        row = QtWidgets.QHBoxLayout()
        row.addWidget(self.filter)
        row.addStretch(1)
        cl.addLayout(row)
        outer.addWidget(card)

        # The composed environment summary.
        card2 = theme.Card()
        c2 = QtWidgets.QVBoxLayout(card2)
        c2.setContentsMargins(20, 18, 20, 18)
        c2.setSpacing(8)
        c2.addWidget(theme.label("Wrapper environment", "sectionTitle"))
        self.env_summary = TextView()
        self.env_summary.setMinimumHeight(120)
        self.env_summary.setLineWrapMode(QtWidgets.QPlainTextEdit.LineWrapMode.WidgetWidth)
        c2.addWidget(self.env_summary)
        outer.addWidget(card2)
        outer.addStretch(1)

        self.filter.toggled.connect(self._filter)
        self._full: list[str] = []
        self._refresh_env()

    def _refresh_env(self) -> None:
        c = self.core.compose()
        lines = [f"engine: {c.engine}"]
        lines += [f"{k}={v}" for k, v in sorted(c.set.items()) if k not in ("NATIV64_RUN",)]
        lines += [f"note: {n}" for n in c.notes]
        lines += [f"error: {e}" for e in c.errors]
        self.env_summary.setPlainText("\n".join(lines))

    def _filter(self) -> None:
        if self.filter.isChecked():
            kept = [ln for ln in self._full if any(k in ln.lower()
                                                    for k in ("error", "warn", "fail", "fatal", "abort"))]
            self.log.setPlainText("".join(kept))
        else:
            self.log.setPlainText("".join(self._full))

    def append(self, text: str) -> None:
        self._full.append(text)
        self._filter()

    def clear(self) -> None:
        self._full.clear()
        self.log.setPlainText("")

    def refresh(self) -> None:
        self._refresh_env()


# The window


class HelpPage(QtWidgets.QWidget):
    def __init__(self):
        super().__init__()
        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(28, 22, 28, 22)
        self.setProperty("ownMargins", True)
        card = theme.Card()
        inner = QtWidgets.QVBoxLayout(card)
        inner.setContentsMargins(26, 20, 26, 20)
        inner.setSpacing(6)
        inner.addWidget(theme.label(WINDOW_TITLE, "heroTitle"))
        inner.addWidget(theme.label("Runs an Xbox Series title natively on Linux without Wine or Proton.", "subtitle"))
        inner.addWidget(theme.label("Host library and loader: MIT or Apache-2.0; larp: GPL-3.0-or-later.", "subtitle"))
        link = QtWidgets.QLabel('<a href="README.md">Read the guide</a>')
        link.setTextInteractionFlags(Qt.TextBrowserInteraction)
        link.linkActivated.connect(lambda url: QtGui.QDesktopServices.openUrl(QtCore.QUrl.fromLocalFile(str(README))))
        inner.addSpacing(6)
        inner.addWidget(link)
        layout.addWidget(card)
        layout.addStretch()


class MainWindow(QtWidgets.QMainWindow):
    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        self.bridge = Bridge()
        self.rec: RunRecord | None = core.current_run()
        self.tail = LogTail(self.rec.log) if self.rec else None
        self.was_running = self.rec is not None
        self.term_sent = False
        self.checking = False
        self.message = ""
        self.setWindowTitle(WINDOW_TITLE)
        theme.apply(QtWidgets.QApplication.instance())
        self.resize(*PLAYER_SIZE)
        # Client-side decorations: no system window frame; the top bar is the launcher's own
        # painted strip (TitleBar) with the minimize/maximize/close buttons.
        self.setWindowFlags(Qt.WindowType.Window | Qt.WindowType.FramelessWindowHint)
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)

        self.settings = SettingsPage(core)
        self.settings.detect_btn.clicked.connect(self.detect_controllers)
        self.run_page = RunPage(core, self.settings)
        self.run_page.card.activated.connect(self.pick_card)
        self.run_page.use_auto.clicked.connect(lambda: self.pick_card(0))
        self.run_page.recheck.clicked.connect(self.recheck_folder)
        self.run_page.choose.clicked.connect(self.choose_game_folder)
        self.run_page.detect.clicked.connect(self.detect_controllers)
        self.run_page.more.clicked.connect(lambda: self.tabs.setCurrentWidget(self.settings))
        self.run_page.shader_details.clicked.connect(lambda: self.open_tool(self.prepare_page))
        self.run_page.open_prepare.triggered.connect(lambda: self.open_tool(self.prepare_page))
        self.run_page.rebuild.triggered.connect(self.rebuild_shaders)
        self.files_ok = self.check_folder()
        self.prepare_page = PreparePage(core)
        self.preparing = core.preparer.running()
        self.prepare_page.rebuild.clicked.connect(self.rebuild_shaders)
        self.prepare_page.start_btn.clicked.connect(self.prepare)
        self.prepare_page.stop_btn.clicked.connect(self.stop_prepare)
        self.history = HistoryPage(core, self.bridge, self.running_dir)
        self.history.latest.connect(self.show_last_run)
        self.settings.changed.connect(self.settings_changed)
        self.settings_changed()
        self.saves = SavesPage(core, self.run_up)
        self.files = FilesPage(core, self.bridge)
        self.tabs = theme.SideNav()
        self.graphics_page = GraphicsPage(core)
        self.console_page = ConsolePage(core)
        groups = (("Launch", ((self.run_page, "Play", "play", theme.PINK),
                              (self.graphics_page, "Graphics", "gpu", theme.ORANGE),
                              (self.console_page, "Wrapper", "console", theme.TEAL),
                              (self.settings, "Settings", "gear", theme.SUBTEXT))),
                  ("Maintenance", ((self.prepare_page, "Prepare", "refresh", theme.YELLOW),
                                   (self.history, "History", "clock", theme.TEAL),
                                   (self.saves, "Saves", "save", theme.PURPLE),
                                   (self.files, "Files", "folder", theme.TEAL))),
                  ("About", ((HelpPage(), "Help", "help", theme.SUBTEXT),)))
        for group, pages in groups:
            self.tabs.add_group(group)
            for page, name, icon, color in pages:
                if page is self.files and not core.paths.checksums.is_file():
                    page.setParent(self)
                    page.hide()
                    continue
                self.tabs.addTab(page, name, theme.icon(icon, color))

        self.tabs.currentChanged.connect(self._page_shown)
        self.show_engine_tools()
        self.state = Label("")
        self.state.setObjectName("footer")
        self.state.setWordWrap(True)
        self.pads_btn = QtWidgets.QPushButton("Controllers")
        self.pads_btn.clicked.connect(self.controllers)
        self.check_btn = QtWidgets.QPushButton("Check")
        self.check_btn.setToolTip("run-native.sh --check: the windowless import check, with the larp binary")
        self.play_btn = QtWidgets.QPushButton("Play")
        self.play_btn.setObjectName("primary")
        self.stop_btn = QtWidgets.QPushButton("Stop")
        self.stop_btn.setObjectName("stop")
        self.play_btn.setMinimumWidth(150)
        self.check_btn.clicked.connect(self.check)
        self.play_btn.clicked.connect(self.play)
        self.stop_btn.clicked.connect(self.stop)
        self.run_page.actions.addWidget(self.stop_btn)
        self.run_page.actions.addWidget(self.play_btn)
        bar = QtWidgets.QHBoxLayout()
        bar.setContentsMargins(28, 6, 28, 10)
        bar.addWidget(self.state, 1)
        self.settings.tools.addWidget(self.pads_btn)
        self.settings.tools.addWidget(self.check_btn)

        sidebar = QtWidgets.QFrame()
        sidebar.setObjectName("sidebar")
        sidebar.setFixedWidth(220)
        side = QtWidgets.QVBoxLayout(sidebar)
        side.setContentsMargins(12, 18, 12, 14)
        side.setSpacing(2)
        side.addWidget(theme.label("nativ64", "appName"))
        side.addWidget(theme.label("LAUNCHER", "appTag"))
        side.addSpacing(6)
        side.addWidget(self.tabs.nav, 1)
        version = theme.label(WINDOW_TITLE.rsplit(" ", 1)[-1], "subtitle")
        side.addWidget(version)

        # The client-side-decorated top bar: title + minimize/maximize/close.
        self.csd_bar = theme.TitleBar(WINDOW_TITLE)
        self.csd_bar.close_requested.connect(self.close)
        self.csd_bar.minimize_requested.connect(self.showMinimized)
        self.csd_bar.maximize_requested.connect(self._toggle_maximize)

        header = QtWidgets.QFrame()
        header.setObjectName("header")
        head = QtWidgets.QHBoxLayout(header)
        head.setContentsMargins(22, 12, 22, 12)
        self.pill = theme.Pill()
        self.page_title = theme.label(self.tabs.tabText(0), "pageTitle")
        self.page_title.setAlignment(Qt.AlignmentFlag.AlignCenter)
        head.addWidget(self.pill)
        head.addWidget(self.page_title, 1)
        head.addSpacing(self.pill.sizeHint().width())

        content = QtWidgets.QWidget()
        content.setObjectName("content")
        right = QtWidgets.QVBoxLayout(content)
        right.setContentsMargins(0, 0, 0, 0)
        right.setSpacing(0)
        right.addWidget(self.csd_bar)
        right.addWidget(header)
        right.addWidget(self.tabs, 1)
        right.addLayout(bar)

        central = QtWidgets.QWidget()
        lay = QtWidgets.QHBoxLayout(central)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(0)
        lay.addWidget(sidebar)
        lay.addWidget(content, 1)
        self.setCentralWidget(central)

        self.bridge.check_done.connect(self._check_done)
        self.bridge.run_summary.connect(self._summary)
        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self.tick)
        self.timer.start(1000)
        self.tick()
        self.history.reload()

    def open_tool(self, page) -> None:
        self.tabs.setCurrentWidget(page)

    def _toggle_maximize(self) -> None:
        if self.isMaximized():
            self.showNormal()
        else:
            self.showMaximized()

    def _page_shown(self, index: int) -> None:
        self.page_title.setText(self.tabs.tabText(index))
        if self.tabs.currentWidget() is self.saves:
            self.saves.refresh()

    def closeEvent(self, event):
        dialog = self.findChild(ImportDialog)
        if dialog is not None and dialog.isVisible():
            if dialog.scanning:
                dialog.request_cancel()
            else:
                dialog.status.setText('Read the result, then close this dialog before exiting.')
            dialog.raise_()
            event.ignore()
        else:
            super().closeEvent(event)

    def settings_changed(self) -> None:
        c = self.core.compose()
        self.run_warnings = c.errors + c.warnings
        self.prepare_binary = Path(c.set.get("NATIV64_RUN") or self.core.paths.larp_binary)
        fill_card_picker(self.run_page.card, self.core)
        vkx = c.engine == "vkx"
        self.vkx = vkx
        self.run_page.card.setVisible(not vkx)
        self.show_engine_tools()
        sole = self.core.paths.detected.sole_vendor()
        mismatch = bool(sole and sole != c.card) and not vkx
        if mismatch:
            self.run_page.use_auto.setText(f"Use {sole.upper()}")
        self.run_page.use_auto.setVisible(mismatch)
        note = self.core.card_status(c)
        if vkx:
            note = f"vkx runs on the NVIDIA card: {self.core.paths.card_name('nvidia')}."
        self.run_page.badges["Graphics card"].setText("check" if note and not vkx else "ok")
        self.run_page.card_note.setText(note)
        self.run_page.card_note.setVisible(bool(note))
        pad = self.settings.combos[PAD_PREFERENCE]
        if pad.currentData():
            controller = pad.currentText()
            if controller.startswith("Saved controller"):
                controller += ": " + pad.currentData().split("/")[-1]
        elif self.settings.pad_inventory and pad.currentText().startswith("Automatic:"):
            controller = pad.currentText()
        else:
            controller = "Automatic. The game uses the first controller it finds."
        self.run_page.badges["Controller"].setText("saved" if pad.currentData() else "auto")
        self.run_page.controller.setText(controller)
        self.prepare_page.show_stamp()
        if hasattr(self, "graphics_page"):
            self.graphics_page.refresh_values()
        if hasattr(self, "console_page"):
            self.console_page.refresh()

    def show_engine_tools(self) -> None:
        """Prepare's wording, its cache-clearing buttons (larp's) and the first-run line follow the
        engine; vkx's prepare fills its pipeline store."""
        vkx = getattr(self, "vkx", False)
        # Clearing the cache is larp's (its caches; vkx's store is one folder).
        self.run_page.rebuild.setVisible(not vkx)
        self.prepare_page.rebuild.setVisible(not vkx)
        self.prepare_page.tip.setVisible(not vkx)
        self.prepare_page.about.setText(PreparePage.ABOUT["vkx" if vkx else "larp"])
        self.vkx_cache = self.core.vkx_pipeline_cache() if vkx else None
        if self.run_page.summary.text() in FIRST_RUN.values():
            self.run_page.summary.setText(FIRST_RUN["vkx" if vkx else "larp"])

    def show_last_run(self, run: history.Run) -> None:
        if self.rec or self.checking or self.message:
            return
        page = self.run_page
        ended = ("closed" if run.exit == 0 else "no exit recorded" if run.exit is None
                 else f"ended with exit {run.exit}")
        page.summary.setText(self.last_run_text(run, ended))
        page.folder_path = str(run.dir)
        page.open_btn.setEnabled(True)
        page.pending_log = run.dir / "title.log"
        page.show_log(page.log_toggle.isChecked())

    @staticmethod
    def last_run_text(run: history.Run, ended: str) -> str:
        text = f"Last run: {when(run.start)[:16]}, {ended}"
        stats = run.summary.get("world") or run.summary.get("front") or {}
        if "mean" in stats:
            where = "world" if run.summary.get("world") else "front end"
            text += f", {stats['mean']:.1f} fps average ({where})"
        return text + "."

    def pick_card(self, index: int) -> None:
        self.core.store.set_many({"card": self.run_page.card.itemData(index)})
        self.settings.refresh()

    def check_folder(self) -> bool:
        ok, text = self.core.title_files()
        self.run_page.badges["Game files"].setText("ok" if ok else "missing")
        self.run_page.game.setText(text)
        return ok

    def recheck_folder(self) -> None:
        self.files_ok = self.check_folder()
        self.tick()

    def choose_game_folder(self) -> None:
        start = str(self.core.paths.game) if self.core.paths.game.is_dir() else str(Path.home())
        folder = QtWidgets.QFileDialog.getExistingDirectory(
            self, "Choose the game folder (the one with MicrosoftGame.config)", start)
        if not folder:
            return
        write_game_dir(self.core.paths.config, folder)
        self.core.paths.game = Path(folder)
        self.recheck_folder()

    def running_dir(self) -> str | None:
        return self.rec.dir if self.rec and self.core.runner.running(self.rec) else None

    def run_up(self) -> bool:
        return bool(self.core.runner.title_up()) or self.core.runner.running(self.rec)

    def tick(self) -> None:
        running = self.core.runner.running(self.rec)
        preparing = self.core.preparer.running()
        self.prepare_page.follow()
        if self.preparing and not preparing:
            self.core.preparer.settle()
            self.prepare_page.follow()
            self.prepare_page.show_stamp()
            self.message = self.prepare_page.progress_state.status()
        self.preparing = preparing
        others = [p for p in self.core.runner.title_up()
                  if not (self.rec and p in self.core.runner.titles_of(self.rec))]
        if self.rec and self.tail:
            if self.tail.poll():
                self.run_page.log.setPlainText("\n".join(self.tail.lines))
                self.run_page.log.verticalScrollBar().setValue(self.run_page.log.verticalScrollBar().maximum())
                self.console_page.append("\n".join(self.tail.lines) + "\n")
            self.run_page.fps.setText(self.tail.fps or "no frame-rate line yet")
            self.run_page.folder.setText(self.rec.dir)
            self.run_page.folder_path = str(self.rec.dir)
            self.run_page.open_btn.setEnabled(True)
        if running:
            titles = self.core.runner.titles_of(self.rec)
            el = history.fmt_length(time.time() - self.rec.started)
            self.run_page.elapsed.setText(el)
            what = f"running (pid {titles[0].pid})" if titles else "starting"
            if self.term_sent:
                what += ", SIGTERM sent"
            self.run_page.state.setText(what)
            fps = self.tail.fps if self.tail else None
            if self.term_sent:
                self.state.setText("Stop sent. Press Force stop if the game does not close.")
            else:
                self.state.setText(f"Running for {el}." + (f" {fps}" if fps else ""))
        elif self.was_running and self.rec:
            self.was_running = False
            self.run_page.state.setText("ended")
            self.message = "Run ended; reading its log…"
            self.state.setText(self.message)
            rec = self.rec
            run_in_thread(lambda: self.bridge.run_summary.emit(history.load_run(Path(rec.dir), self.core.cache)))
        elif others:
            self.state.setText(f"A {self.core.runner.name} not started here is up (pid {others[0].pid}): Play is off.")
        elif preparing and not self.core.preparer.ours():
            pids = ", ".join(str(p.pid) for p in self.core.preparer.procs())
            self.state.setText(f"A prepare started elsewhere is running (pid {pids}): Play is off until it ends.")
        elif preparing:
            self.state.setText(f"A prepare is running: Play is off until it ends. {self.prepare_page.progress_state.status()}")
        else:
            idle = "Ready." if self.files_ok else "Choose the game folder to play."
            self.state.setText(self.saves.recovery_notice or self.message or idle)
        run_up = running or bool(others)
        self.prepare_page.update_state(preparing, run_up)
        self.run_page.profiles.set_run_up(bool(run_up or preparing))
        if not self.files_ok:
            self.prepare_page.start_btn.setEnabled(False)
            self.prepare_page.why.setText("Choose the game folder before preparing shaders.")
        state = self.core.preparer.readiness(self.prepare_binary)
        progress = None
        if preparing:
            progress = self.prepare_page.progress_state.status() if self.core.preparer.ours() else "Preparing elsewhere."
        cache_note = core_mod.vkx_cache_note(self.vkx_cache) if self.vkx and not preparing else ""
        self.run_page.show_shaders(state, self.files_ok, progress, self.prepare_page.stamp, cache_note)
        lines = list(self.run_warnings)
        if not preparing and state not in {"ready", "missing-binary"}:
            lines.append(prep.HINT_CARD if state == "other-card" else prep.HINT)
        hint = "\n".join(lines)
        self.run_page.hint.setText(hint)
        self.run_page.hint.setVisible(bool(hint))
        self.play_btn.setEnabled(self.files_ok and not run_up and not self.checking and not preparing)
        if running:
            self.run_page.summary.setText(self.state.text())
        self.stop_btn.setEnabled(running)
        self.stop_btn.setText("Force stop" if running and self.term_sent else "Stop")
        self.check_btn.setEnabled(not running and not others and not self.checking)
        self.pads_btn.setEnabled(self.check_btn.isEnabled())
        self.settings.detect_btn.setEnabled(self.check_btn.isEnabled())
        self.run_page.detect.setEnabled(self.settings.detect_btn.isEnabled())
        if running:
            self.pill.show_state("Running", "running")
            self.run_page.headline.setText("Running")
        elif others:
            self.pill.show_state("Running elsewhere", "busy")
            self.run_page.headline.setText("Running elsewhere")
        elif preparing:
            self.pill.show_state("Preparing", "busy")
            self.run_page.headline.setText("Preparing shaders")
        else:
            self.pill.show_state("Stopped", "stopped")
            self.run_page.headline.setText("Ready to play" if self.play_btn.isEnabled() else "Not ready yet")
        self.saves._selection()

    def folder_allows_start(self) -> bool:
        self.files_ok = self.check_folder()
        if self.files_ok:
            return True
        self.message = ""
        self.tick()
        return False

    def not_started(self, reason: str) -> None:
        self.message = f"Not started: {reason}"
        self.state.setText(self.message)
        QtWidgets.QMessageBox.warning(self, "Not started", mask_user(reason))

    def play(self) -> None:
        if not self.folder_allows_start():
            return
        self.settings._extra_done()
        try:
            self.rec = self.core.play()
        except RunError as e:
            self.not_started(str(e))
            return
        except OSError as e:
            self.not_started(f"Could not start the run: {e}")
            return
        self.run_page.pending_log = None
        self.tail = LogTail(self.rec.log)
        self.console_page.clear()
        self.was_running = True
        self.term_sent = False
        self.run_page.result.setText("")
        self.run_page.log.clear()
        self.tick()

    def rebuild_shaders(self) -> None:
        if not self.folder_allows_start():
            self.not_started("Choose the game folder before rebuilding shaders.")
            return
        self.settings._extra_done()
        try:
            inventory = self.core.cache_inventory()
        except (OSError, prep.PrepareError) as e:
            self.not_started(str(e))
            return
        names = "\n".join(name for name, _ in inventory.entries) or "No cache files found."
        prompt = (f"Delete these entries in {self.core.preparer.cache} ({human_size(inventory.size)} on disk)?"
                  f"\n\n{names}\n\nPreparing again takes about 12 minutes or more. The first drive may stutter.")
        buttons = QtWidgets.QMessageBox.StandardButton
        if QtWidgets.QMessageBox.question(self, "Rebuild shader cache?", mask_user(prompt),
                                          buttons.Yes | buttons.Cancel, buttons.Cancel) == buttons.Yes:
            self._prepare(inventory)

    def prepare(self) -> None:
        self._prepare()

    def _prepare(self, inventory=None) -> None:
        if not self.folder_allows_start():
            return
        self.settings._extra_done()
        try:
            self.core.prepare(clear=inventory)
        except prep.PrepareError as e:
            self.not_started(str(e))
            return
        self.preparing = True
        self.prepare_page._seen = None
        self.prepare_page.log.clear()
        self.prepare_page.status.setText("Starting…")
        self.prepare_page.bar.setValue(0)
        self.tick()

    def stop_prepare(self) -> None:
        sent = self.core.preparer.stop()
        self.prepare_page.status.setText(
            "Stopping: the item in hand finishes first." if sent else "No prepare process found; nothing sent.")
        self.tick()

    def stop(self) -> None:
        if not self.rec:
            return
        kill = self.term_sent
        sent = self.core.runner.stop(self.rec, kill=kill)
        if sent:
            self.term_sent = True
            self.run_page.result.setText(f"{'SIGKILL' if kill else 'SIGTERM'} sent to {', '.join(map(str, sent))}."
                                         + ("" if kill else " A second click on the button sends SIGKILL."))
        else:
            self.run_page.result.setText(f"No {self.rec.name} of this run found yet; nothing sent.")
        self.tick()

    def detect_controllers(self) -> None:
        self.settings._extra_done()
        self._start_check("Detect controllers", lambda: self.core.list_pads(picker=True))

    def controllers(self) -> None:
        self.settings._extra_done()
        self._start_check("Controllers", self.core.list_pads)

    def check(self) -> None:
        self._start_check("Check", self.core.check)

    def _start_check(self, label, action) -> None:
        self.checking = True
        self.check_label = label
        self.message = f"{label} under way…"
        self.tick()
        run_in_thread(lambda: self.bridge.check_done.emit(*action()))

    def _check_done(self, code: int, text: str) -> None:
        self.checking = False
        if self.check_label == "Detect controllers" and code == 0:
            self.settings.pad_inventory = text
            self.settings.refresh()
            rows = picker_rows(text, False)
            self.message = f"Found {len(rows)} usable controller(s)." if rows else "No usable controller found."
            self.tick()
            return
        last = [line for line in text.splitlines() if line.strip()][-12:]
        self.message = f"{self.check_label}: exit {code}" + (" (passed)" if code == 0 else " (failed)")
        self.run_page.result.setText(f"{self.check_label}: exit {code}")
        self.run_page.pending_log = None
        self.run_page.log.setPlainText(text[-200000:])
        self.run_page.summary.setText(self.message)
        self.run_page.log.setToolTip(mask_user("\n".join(last)))
        self.tick()

    def _summary(self, run: history.Run) -> None:
        line = history.one_line(run)
        self.run_page.result.setText(line)
        ended = ("You stopped the game" if self.term_sent else "The game closed" if run.exit == 0
                 else "The game stopped unexpectedly")
        self.message = f"{ended} after {history.fmt_length(run.length)}."
        self.run_page.summary.setText(self.last_run_text(run, ended.lower()))
        self.state.setText(self.message)
        self.term_sent = False
        self.history.reload()
        self.saves.refresh()


def save_window_icon(path: Path) -> None:
    """The game window's icon as a picture: the theme's applications-games, the icon larp's window
    names to the compositor. vkx's SDL window can only send a picture (NATIV64_WINDOW_ICON_PNG)."""
    icon = QtGui.QIcon.fromTheme("applications-games")
    if icon.isNull():
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    icon.pixmap(256, 256).save(str(path), "PNG")


def run_gui(core: Core) -> int:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    app.setApplicationName("nativ64-launcher")
    app.setDesktopFileName("nativ64-launcher")
    save_window_icon(core.paths.window_icon)
    w = MainWindow(core)
    w.show()
    return app.exec()
