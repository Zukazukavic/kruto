"""The Saves page's source picker and import preview."""

import queue
import threading
from pathlib import Path

from PySide6 import QtCore, QtWidgets

from .paths import mask_user


class ImportDialog(QtWidgets.QDialog):
    def __init__(self, importer, parent=None):
        super().__init__(parent)
        self.importer = importer
        self.setWindowTitle('Import from larp (Wine/Windows)')
        self.sources = QtWidgets.QComboBox()
        self.sources.setPlaceholderText("Choose a source")
        self.browse = QtWidgets.QPushButton('Choose folder…')
        self.deep = QtWidgets.QPushButton('Scan more drives')
        self.stop = QtWidgets.QPushButton('Cancel')
        self.overwrite = QtWidgets.QCheckBox('Overwrite existing containers')
        self.config = QtWidgets.QPlainTextEdit()
        self.config.setMaximumHeight(56)
        self.config.setPlaceholderText("Native config IDs, one per line. Leave empty for the game's own (~none for no ID)")
        self.config.textChanged.connect(self._invalidate)
        self.report = QtWidgets.QPlainTextEdit()
        self.report.setReadOnly(True)
        self.status = QtWidgets.QLabel()
        self.status.setTextFormat(QtCore.Qt.TextFormat.PlainText)
        self.preview = QtWidgets.QPushButton('Preview import')
        self.apply = QtWidgets.QPushButton('Import')
        self.close_btn = QtWidgets.QPushButton('Close')
        self.apply.setEnabled(False)
        self.hits = {}
        self.events = queue.SimpleQueue()
        self.cancelled = threading.Event()
        self.scanning = False
        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self._poll)
        self.finished.connect(lambda _: self.cancelled.set())
        layout = QtWidgets.QVBoxLayout(self)
        destination = QtWidgets.QLabel(mask_user(f'Destination: {importer.destination}'))
        destination.setTextFormat(QtCore.Qt.TextFormat.PlainText)
        layout.addWidget(destination)
        layout.addWidget(self.sources)
        bar = QtWidgets.QHBoxLayout()
        for b in [self.browse, self.deep, self.stop]:
            bar.addWidget(b)
        layout.addLayout(bar)
        for w in [self.status, self.config, self.overwrite, self.report]:
            layout.addWidget(w)
        actions = QtWidgets.QHBoxLayout()
        for b in [self.preview, self.apply, self.close_btn]:
            actions.addWidget(b)
        layout.addLayout(actions)
        self.close_btn.clicked.connect(self.reject)
        self.deep.clicked.connect(lambda: self._scan(True))
        self.stop.clicked.connect(self.request_cancel)
        self.browse.clicked.connect(self._browse)
        self.sources.currentIndexChanged.connect(self._invalidate)
        self.overwrite.toggled.connect(self._invalidate)
        self.preview.clicked.connect(lambda: self._run(True))
        self.apply.clicked.connect(lambda: self._run(False))
        self.resize(800, 360)
        self._scan(False)

    def request_cancel(self):
        self.cancelled.set()
        self.status.setText('Cancellation requested. Waiting for the result; publication cannot be interrupted.')

    def reject(self):
        if self.scanning:
            self.request_cancel()
        else:
            super().reject()

    def closeEvent(self, event):
        if self.scanning:
            self.request_cancel()
            event.ignore()
        else:
            super().closeEvent(event)

    def _invalidate(self):
        self.report.clear()
        self.apply.setEnabled(False)
        self.preview.setEnabled(self.sources.currentIndex() >= 0 and not self.scanning)

    def _browse(self):
        path = QtWidgets.QFileDialog.getExistingDirectory(self, 'Wine prefix, larp install, data, title or saves folder')
        if path:
            self.sources.addItem(mask_user(path), path)
            self.sources.setCurrentIndex(self.sources.count() - 1)

    def _busy(self, text):
        self.scanning = True
        self._invalidate()
        self.deep.setEnabled(False)
        self.browse.setEnabled(False)
        self.stop.setEnabled(True)
        for widget in (self.config, self.overwrite, self.sources):
            widget.setEnabled(False)
        self.status.setText(text)
        self.cancelled.clear()
        self.timer.start(75)

    def _scan(self, walk):
        self._busy('Looking for saves…')
        # The worker holds no Qt widgets.
        events, cancel, importer = self.events, self.cancelled, self.importer

        def worker():
            try:
                for hit in importer.discover(walk, lambda d: events.put(('progress', d)), cancel.is_set):
                    events.put(('hit', hit))
                events.put(('done', 'Scan cancelled' if cancel.is_set() else 'Scan complete'))
            except Exception as e:  # Always deliver a terminal event to the waiting dialog.
                events.put(('done', str(e)))

        threading.Thread(target=worker, daemon=True).start()

    def _poll(self):
        while not self.events.empty():
            event, value = self.events.get()
            if event == 'hit' and value.path not in self.hits:
                self.hits[value.path] = value
                self.sources.addItem(mask_user(value.description()), str(value.path))
            elif event == 'progress':
                self.status.setText(mask_user(value))
            elif event in ('done', 'result'):
                self.timer.stop()
                self.scanning = False
                self.deep.setEnabled(True)
                self.browse.setEnabled(True)
                self.stop.setEnabled(False)
                for widget in (self.config, self.overwrite, self.sources):
                    widget.setEnabled(True)
                if event == 'result':
                    self._result(*value)
                    continue
                self.sources.setCurrentIndex(0 if self.sources.count() == 1 else -1)
                if self.sources.count() > 1:
                    value += '. Choose a source.'
                self._invalidate()
                self.status.setText(mask_user(value))

    def _run(self, preview):
        source = Path(self.sources.currentData())
        overwrite, config = self.overwrite.isChecked(), self.config.toPlainText().splitlines() or None
        self._busy('Previewing…' if preview else 'Importing…')
        events, cancel, importer = self.events, self.cancelled, self.importer

        def worker():
            try:
                ok, text = importer.run(source, preview, overwrite, config, cancel.is_set)
            except Exception as e:  # Always deliver a terminal event to the waiting dialog.
                ok, text = False, str(e)
            events.put(('result', (preview, ok, text)))

        threading.Thread(target=worker, daemon=False).start()

    def _result(self, preview, ok, text):
        self._invalidate()
        self.report.setPlainText(mask_user(text))
        if not ok:
            self.status.setText('Preview failed' if preview else 'Import failed. See report below.')
        else:
            self.status.setText('Preview only. Check the destination paths before importing.' if preview else 'Import finished')
        self.apply.setEnabled(ok and preview and any(line.endswith((': would import', ': would overwrite')) for line in text.splitlines()))
