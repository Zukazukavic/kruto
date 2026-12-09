"""The window: Settings, Run, Prepare, History, Saves and Files pages over the core."""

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

from . import WINDOW_TITLE, checksums, history, saves
from . import prepare as prep
from .core import Core, PAD_PREFERENCE, picker_rows
from .larp_saves import Importer
from .save_import_dialog import ImportDialog
from .paths import mask_user
from .runs import RunError, RunRecord

README = Path(__file__).resolve().parents[3] / "README.md"

TAIL_START = 512 << 10  # bytes of an existing log read when following it
TAIL_MOST = 4 << 20  # most bytes read a tick; beyond, jump ahead
TAIL_LINES = 40


class Label(QtWidgets.QLabel):
    """A label whose text never shows the user's name in a path (`mask_user`)."""

    def __init__(self, text: str = "", *args):
        super().__init__(mask_user(text), *args)

    def setText(self, text: str) -> None:
        super().setText(mask_user(text))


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


class SettingsPage(QtWidgets.QWidget):
    changed = Signal()

    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        self.combos: dict[str, QtWidgets.QComboBox] = {}
        self._stamp = None
        self.pad_inventory = ""

        left = QtWidgets.QWidget()
        lv = QtWidgets.QVBoxLayout(left)
        for gid, glabel in core.table.groups:
            box = QtWidgets.QGroupBox(glabel)
            grid = QtWidgets.QGridLayout(box)
            grid.setColumnStretch(1, 1)
            row = 0
            for s in [s for s in core.table.switches if s.group == gid]:
                name = html.escape(s.label)
                if s.experiment:
                    name += ' <span style="color:#b25d00">experiment</span>'
                title = Label(f"<b>{name}</b>")
                title.setWordWrap(True)
                text = s.description
                if s.apply == "card":
                    text += " On this computer: " + ", ".join(
                        f"{c.label} is the card whose name holds \u201c{core.paths.card_name(c.value)}\u201d"
                        for c in s.choices) + "."
                desc = Label(text)
                desc.setWordWrap(True)
                desc.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
                combo = QtWidgets.QComboBox()
                combo.setMinimumWidth(200)
                combo.setSizeAdjustPolicy(QtWidgets.QComboBox.SizeAdjustPolicy.AdjustToContents)
                where = "victory-settings.txt" if s.in_victory_file else "the launcher's settings"
                for widget in (title, desc, combo):
                    widget.setToolTip(f"{s.var or s.id}: stored in {where}")
                combo.currentIndexChanged.connect(lambda _i, sid=s.id: self._picked(sid))
                if s.free:
                    # a value may be typed in; it is stored when the typing ends
                    combo.setEditable(True)
                    combo.setInsertPolicy(QtWidgets.QComboBox.InsertPolicy.NoInsert)
                    combo.lineEdit().editingFinished.connect(lambda sid=s.id: self._typed(sid))
                self.combos[s.id] = combo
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
                    row += 1
            lv.addWidget(box)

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
        lv.addWidget(extra_box)
        lv.addStretch(1)

        scroll = QtWidgets.QScrollArea()
        scroll.setWidget(left)
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QtWidgets.QFrame.Shape.NoFrame)

        right = QtWidgets.QWidget()
        right.setMinimumWidth(360)
        right.setMaximumWidth(460)
        rv = QtWidgets.QVBoxLayout(right)
        pbox = QtWidgets.QGroupBox("Presets")
        pg = QtWidgets.QGridLayout(pbox)
        self.preset = QtWidgets.QComboBox()
        self.load_btn = QtWidgets.QPushButton("Load")
        self.save_btn = QtWidgets.QPushButton("Save current as…")
        self.del_btn = QtWidgets.QPushButton("Delete")
        self.load_btn.clicked.connect(self._load_preset)
        self.save_btn.clicked.connect(self._save_preset)
        self.del_btn.clicked.connect(self._delete_preset)
        self.preset.currentIndexChanged.connect(lambda _i: self._preset_buttons())
        pg.addWidget(self.preset, 0, 0, 1, 2)
        pg.addWidget(self.load_btn, 0, 2)
        pg.addWidget(self.save_btn, 1, 0, 1, 2)
        pg.addWidget(self.del_btn, 1, 2)
        rv.addWidget(pbox)
        self.defaults_btn = QtWidgets.QPushButton("Back to defaults")
        self.defaults_btn.clicked.connect(self._defaults)
        rv.addWidget(self.defaults_btn)
        rv.addWidget(Label("<b>Next run differs from the defaults in</b>"))
        self.diff = TextView()
        self.diff.setReadOnly(True)
        self.diff.setFont(fixed_font())
        self.diff.setLineWrapMode(QtWidgets.QPlainTextEdit.LineWrapMode.WidgetWidth)
        rv.addWidget(self.diff, 1)
        files = Label(
            f"VICTORY_* choices: {core.paths.victory_settings}\n"
            f"Other choices: {core.paths.own_settings}")
        files.setWordWrap(True)
        files.setForegroundRole(QtGui.QPalette.ColorRole.PlaceholderText)
        files.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        rv.addWidget(files)

        lay = QtWidgets.QHBoxLayout(self)
        lay.addWidget(scroll, 1)
        lay.addWidget(right)

        self.refresh()
        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self._poll_files)
        self.timer.start(2000)

    def _file_stamp(self):
        out = []
        for p in (self.core.paths.victory_settings, self.core.paths.own_settings):
            try:
                st = p.stat()
                out.append((st.st_mtime_ns, st.st_size))
            except FileNotFoundError:
                out.append(None)
        return tuple(out)

    def _poll_files(self) -> None:
        if self._file_stamp() != self._stamp and not any(c.view().isVisible() for c in self.combos.values()):
            self.refresh()

    def refresh(self) -> None:
        values = self.core.store.values()
        for s in self.core.table.switches:
            combo = self.combos[s.id]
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
        self.fill_presets()
        self._stamp = self._file_stamp()
        self.update_diff()

    BUILTIN = " (built-in)"

    def fill_presets(self, chosen: str | None = None) -> None:
        """The user's presets and the built-in profiles, the built-ins marked. Each item's data
        is its name."""
        presets = self.core.presets
        names = presets.names()
        cur = self.preset.currentData() if chosen is None else chosen
        self.preset.blockSignals(True)
        self.preset.clear()
        for name in names:
            if presets.is_builtin(name):
                p = presets.profiles()[name]
                self.preset.addItem(name + self.BUILTIN, name)
                tip = "Built-in profile: it cannot be deleted. " + ("Played." if p.played else "It has never run.")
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
        self._preset_buttons()

    def _preset_buttons(self) -> None:
        name = self.preset.currentData()
        self.load_btn.setEnabled(bool(name))
        self.del_btn.setEnabled(bool(name) and not self.core.presets.is_builtin(name))

    def update_diff(self) -> None:
        c = self.core.compose()
        # Match the runner after inherited variables and the extra line. Keep the
        # stored scale choice so switching back to TAA2 restores it.
        provider = c.environ(os.environ).get("LARP_UPSCALER", "off").strip().lower()
        self.combos["LARP_NATIVE_RENDER"].setEnabled(provider in {"off", "0"})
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
        self.core.store.set(sid, value)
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
        self.core.store.defaults()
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
            presets.save(name, self.core.store.snapshot())
            self.refresh()
            self.fill_presets(name)

    def _load_preset(self) -> None:
        name = self.preset.currentData()
        if name:
            self.core.store.apply_snapshot(self.core.presets.get(name))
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
            self.refresh()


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


class RunPage(QtWidgets.QWidget):
    def __init__(self, core: Core):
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
        self.hint.setStyleSheet("color: #b25d00")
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
        lay = QtWidgets.QVBoxLayout(self)
        lay.addWidget(self.hint)
        lay.addLayout(form)
        lay.addWidget(Label("<b>Last log lines</b>"))
        lay.addWidget(self.log, 1)
        row = QtWidgets.QHBoxLayout()
        row.addStretch(1)
        row.addWidget(self.open_btn)
        lay.addLayout(row)


# Prepare


class PreparePage(QtWidgets.QWidget):
    ABOUT = "Prepare translates shaders without starting the game. Pipelines are built during play."

    def __init__(self, core: Core):
        super().__init__()
        self.core = core
        self._seen = None
        self.progress_state = prep.Progress()
        about = Label(self.ABOUT)
        about.setWordWrap(True)
        self.last = Label("")
        self.last.setWordWrap(True)
        self.last.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        form = QtWidgets.QFormLayout()
        form.addRow("<b>Last prepare</b>", self.last)
        self.why = Label("")
        self.why.setWordWrap(True)
        self.why.setStyleSheet("color: #b25d00")
        self.bar = QtWidgets.QProgressBar()
        self.bar.setRange(0, 1000)
        self.bar.setValue(0)
        self.bar.setFormat("")
        self.status = Label("No prepare has run from here yet.")
        self.status.setWordWrap(True)
        self.status.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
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
        self.stop_btn = QtWidgets.QPushButton("Stop")
        bar = QtWidgets.QHBoxLayout()
        bar.addWidget(self.why, 1)
        bar.addWidget(self.stop_btn)
        bar.addWidget(self.start_btn)
        lay = QtWidgets.QVBoxLayout(self)
        lay.addWidget(about)
        lay.addLayout(form)
        lay.addWidget(self.bar)
        lay.addWidget(self.status)
        lay.addWidget(Label("<b>Last lines</b>"))
        lay.addWidget(self.log, 1)
        lay.addLayout(bar)
        self.show_stamp()

    def show_stamp(self) -> None:
        st = prep.read_stamp(self.core.preparer.stamp)
        if not st:
            self.last.setText("none finished yet")
            return
        try:
            at = when(float(st.get("finished", "0")))
        except ValueError:
            at = "?"
        if self.core.preparer.other_card():
            stale = " (for another card than the chosen one)"
        elif self.core.preparer.unprepared():
            stale = " (for another build than the current one)"
        else:
            stale = ""
        self.last.setText(f"{at}{stale}: {st.get('shaders_translated', '0')} shaders translated, "
                          f"{st.get('shaders_there', '0')} already there, {st.get('seconds', '?')} s")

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
        bar = QtWidgets.QHBoxLayout()
        bar.addWidget(self.status, 1)
        for b in (self.refresh_btn, self.open_btn, self.backup_btn, self.restore_btn, self.import_btn):
            bar.addWidget(b)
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


# The window


class HelpPage(QtWidgets.QWidget):
    def __init__(self):
        super().__init__()
        layout = QtWidgets.QVBoxLayout(self)
        layout.addWidget(QtWidgets.QLabel(WINDOW_TITLE))
        layout.addWidget(QtWidgets.QLabel("Runs an Xbox Series title natively on Linux without Wine or Proton."))
        layout.addWidget(QtWidgets.QLabel("Host library and loader: MIT or Apache-2.0; larp: GPL-3.0-or-later."))
        link = QtWidgets.QLabel('<a href="README.md">Read the guide</a>')
        link.setTextInteractionFlags(Qt.TextBrowserInteraction)
        link.linkActivated.connect(lambda url: QtGui.QDesktopServices.openUrl(QtCore.QUrl.fromLocalFile(str(README))))
        layout.addWidget(link)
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
        self.resize(1180, 820)

        self.settings = SettingsPage(core)
        self.settings.detect_btn.clicked.connect(self.detect_controllers)
        self.run_page = RunPage(core)
        self.prepare_page = PreparePage(core)
        self.preparing = core.preparer.running()
        self.prepare_page.start_btn.clicked.connect(self.prepare)
        self.prepare_page.stop_btn.clicked.connect(self.stop_prepare)
        self.history = HistoryPage(core, self.bridge, self.running_dir)
        self.settings.changed.connect(self.settings_changed)
        self.settings_changed()
        self.saves = SavesPage(core, self.run_up)
        self.files = FilesPage(core, self.bridge)
        self.tabs = QtWidgets.QTabWidget()
        for page, name in ((self.settings, "Settings"), (self.run_page, "Run"), (self.prepare_page, "Prepare"),
                           (self.history, "History"),
                           (self.saves, "Saves"), (self.files, "Files"), (HelpPage(), "Help")):
            self.tabs.addTab(page, name)

        self.tabs.currentChanged.connect(lambda _: self.saves.refresh() if self.tabs.currentWidget() is self.saves else None)
        self.state = Label("")
        self.state.setWordWrap(True)
        self.pads_btn = QtWidgets.QPushButton("Controllers")
        self.pads_btn.clicked.connect(self.controllers)
        self.check_btn = QtWidgets.QPushButton("Check")
        self.check_btn.setToolTip("run-native.sh --check: the windowless import check, with the larp binary")
        self.play_btn = QtWidgets.QPushButton("Play")
        self.stop_btn = QtWidgets.QPushButton("Stop")
        f = self.play_btn.font()
        f.setBold(True)
        self.play_btn.setFont(f)
        self.play_btn.setMinimumWidth(120)
        self.check_btn.clicked.connect(self.check)
        self.play_btn.clicked.connect(self.play)
        self.stop_btn.clicked.connect(self.stop)
        bar = QtWidgets.QHBoxLayout()
        bar.addWidget(self.state, 1)
        bar.addWidget(self.pads_btn)
        bar.addWidget(self.check_btn)
        bar.addWidget(self.stop_btn)
        bar.addWidget(self.play_btn)

        central = QtWidgets.QWidget()
        lay = QtWidgets.QVBoxLayout(central)
        lay.addWidget(self.tabs, 1)
        lay.addLayout(bar)
        self.setCentralWidget(central)

        self.bridge.check_done.connect(self._check_done)
        self.bridge.run_summary.connect(self._summary)
        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self.tick)
        self.timer.start(1000)
        self.tick()
        self.history.reload()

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
        self.run_warnings = self.core.compose().warnings
        self.prepare_page.show_stamp()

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
            self.state.setText(f"Run {what}, {el}: {self.tail.fps if self.tail and self.tail.fps else ''}")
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
            self.state.setText(self.message or self.saves.recovery_notice or "No run up.")
        run_up = running or bool(others)
        self.prepare_page.update_state(preparing, run_up)
        lines = list(self.run_warnings)
        if not preparing and self.core.preparer.unprepared():
            lines.append(prep.HINT_CARD if self.core.preparer.other_card() else prep.HINT)
        hint = "\n".join(lines)
        self.run_page.hint.setText(hint)
        self.run_page.hint.setVisible(bool(hint))
        self.play_btn.setEnabled(not running and not others and not self.checking and not preparing)
        self.stop_btn.setEnabled(running)
        self.stop_btn.setText("Kill (SIGKILL)" if running and self.term_sent else "Stop")
        self.check_btn.setEnabled(not running and not others and not self.checking)
        self.pads_btn.setEnabled(self.check_btn.isEnabled())
        self.settings.detect_btn.setEnabled(self.check_btn.isEnabled())
        self.saves._selection()

    def play(self) -> None:
        self.settings._extra_done()
        try:
            self.rec = self.core.play()
        except RunError as e:
            QtWidgets.QMessageBox.warning(self, "Not started", mask_user(str(e)))
            return
        except OSError as e:
            QtWidgets.QMessageBox.warning(self, "Not started", mask_user(f"Could not start the run: {e}"))
            return
        self.tail = LogTail(self.rec.log)
        self.was_running = True
        self.term_sent = False
        self.run_page.result.setText("")
        self.run_page.log.clear()
        self.tabs.setCurrentWidget(self.run_page)
        self.tick()

    def prepare(self) -> None:
        self.settings._extra_done()
        try:
            self.core.prepare()
        except prep.PrepareError as e:
            QtWidgets.QMessageBox.warning(self, "Not started", mask_user(str(e)))
            return
        self.preparing = True
        self.prepare_page._seen = None
        self.prepare_page.log.clear()
        self.prepare_page.status.setText("Starting…")
        self.prepare_page.bar.setValue(0)
        self.tabs.setCurrentWidget(self.prepare_page)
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
        self.tabs.setCurrentWidget(self.run_page)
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
        self.run_page.log.setPlainText(text[-200000:])
        if code != 0:
            self.tabs.setCurrentWidget(self.run_page)
        self.run_page.log.setToolTip(mask_user("\n".join(last)))
        self.tick()

    def _summary(self, run: history.Run) -> None:
        line = history.one_line(run)
        self.run_page.result.setText(line)
        self.message = f"Run ended: {line}"
        self.state.setText(self.message)
        self.term_sent = False
        self.history.reload()
        self.saves.refresh()


def run_gui(core: Core) -> int:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    app.setApplicationName("nativ64-launcher")
    app.setDesktopFileName("nativ64-launcher")
    w = MainWindow(core)
    w.show()
    return app.exec()
