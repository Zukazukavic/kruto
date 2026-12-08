"""The window, offscreen (QT_QPA_PLATFORM=offscreen): no window opens on the desktop."""

import os
import time
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import close_window, TempHome, wait_for  # noqa: E402
from PySide6 import QtWidgets  # noqa: E402

from nativ64_launcher import gui  # noqa: E402

APP = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])


def pump(pred=lambda: False, timeout=10.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        APP.processEvents()
        if pred():
            return True
        time.sleep(0.02)
    APP.processEvents()
    return pred()


class Window(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
        self.c, self.name = self.core()
        self.w = gui.MainWindow(self.c)

    def tearDown(self):
        rec = self.c.runner.current()
        if rec and self.c.runner.running(rec):
            self.c.runner.stop(rec, kill=True)
            wait_for(lambda: not self.c.runner.running(rec))
        close_window(self.w)
        super().tearDown()

    def test_window_title(self):
        self.assertEqual(self.w.windowTitle(), "nativ64 launcher 1.0.0")

    def test_help_is_the_last_tab_with_no_menu_bar(self):
        self.assertIsNone(self.w.menuWidget())  # menuBar() would create one.
        tabs = self.w.tabs
        self.assertEqual([tabs.tabText(i) for i in range(tabs.count())],
                         ["Settings", "Run", "Prepare", "History", "Saves", "Files", "Help"])
        tabs.setCurrentIndex(tabs.count() - 1)
        labels = tabs.currentWidget().findChildren(QtWidgets.QLabel)
        text = "\n".join(label.text() for label in labels)
        for part in (self.w.windowTitle(), "Xbox Series", "Linux without Wine or Proton",
                     "MIT or Apache-2.0", "GPL-3.0-or-later"):
            self.assertIn(part, text)
        for forbidden in ("/home", "/mnt", "192.168", "@"):
            self.assertNotIn(forbidden, text)
        url = "README.md"
        link = next(label for label in labels if f'href="{url}"' in label.text())
        with patch.object(gui.QtGui.QDesktopServices, "openUrl") as open_url:
            link.linkActivated.emit(url)
            open_url.assert_called_once_with(gui.QtCore.QUrl.fromLocalFile(str(gui.README)))

    def test_a_combo_change_is_written_and_shown_in_the_diff(self):
        combo = self.w.settings.combos["VICTORY_DSP_GAIN"]
        self.assertEqual(combo.currentData(), "")
        self.assertIn("nothing", self.w.settings.diff.toPlainText())
        combo.setCurrentIndex([combo.itemData(i) for i in range(combo.count())].index("1"))
        self.assertIn("VICTORY_DSP_GAIN=1", self.c.paths.victory_settings.read_text())
        self.assertIn("VICTORY_DSP_GAIN=1", self.w.settings.diff.toPlainText())
        self.w.settings.defaults_btn.click()
        self.assertEqual(self.w.settings.combos["VICTORY_DSP_GAIN"].currentData(), "")
        self.assertFalse(self.c.paths.victory_settings.read_text().strip())

    def test_an_outside_change_of_the_file_shows(self):
        self.c.paths.victory_settings.parent.mkdir(parents=True, exist_ok=True)
        self.c.paths.victory_settings.write_text("VICTORY_DSP_CONVOLVE=0\nVICTORY_DSP_GAIN=0.7\n")
        self.w.settings._poll_files()
        self.assertEqual(self.w.settings.combos["VICTORY_DSP_CONVOLVE"].currentData(), "0")
        self.assertEqual(self.w.settings.combos["VICTORY_DSP_GAIN"].currentText(), "Other: 0.7")

    def test_the_screen_is_typed_in(self):
        combo = self.w.settings.combos["NATIV64_OUTPUT"]
        self.assertTrue(combo.isEditable())
        self.assertEqual(combo.currentData(), "")
        self.assertFalse(self.w.settings.combos["NATIV64_WINDOW"].isEditable())
        edit = combo.lineEdit()

        def type_in(text):
            edit.setText(text)
            edit.setModified(True)
            edit.editingFinished.emit()

        type_in(" HDMI-A-3 ")
        self.assertEqual(self.c.store.values()["NATIV64_OUTPUT"], "HDMI-A-3")
        self.assertIn("NATIV64_OUTPUT=HDMI-A-3", self.w.settings.diff.toPlainText())
        self.w.settings.refresh()
        self.assertEqual(combo.currentText(), "HDMI-A-3")
        # the default's label as shown means the default
        type_in(combo.itemText(0))
        self.assertEqual(self.c.store.values()["NATIV64_OUTPUT"], "")
        # picking the default from the list after a typed value
        type_in("DP-4")
        self.assertEqual(self.c.store.values()["NATIV64_OUTPUT"], "DP-4")
        self.assertEqual(combo.currentIndex(), -1)
        combo.setCurrentIndex(0)
        self.assertEqual(self.c.store.values()["NATIV64_OUTPUT"], "")
        type_in("DP-4")
        type_in("")
        self.assertNotIn("NATIV64_OUTPUT", self.c.compose().set)
        self.w.settings.refresh()
        self.assertEqual(combo.currentData(), "")

    def test_play_follow_stop(self):
        self.c.store.set_many({}, extra="FAKE_MODE=hold")
        self.w.settings.refresh()
        self.w.play_btn.click()
        rec = self.w.rec
        self.assertIsNotNone(rec)
        self.assertTrue(pump(lambda: (self.w.tick() or True) and "12.5 fps" in self.w.run_page.fps.text()))
        self.assertTrue(self.w.stop_btn.isEnabled())
        self.assertFalse(self.w.play_btn.isEnabled())
        self.assertIn("draws/frame", self.w.run_page.log.toPlainText())
        self.w.stop_btn.click()
        self.assertTrue(pump(lambda: (self.w.tick() or True) and "exit 143" in self.w.run_page.result.text()))
        self.assertTrue(self.w.play_btn.isEnabled())
        self.assertTrue(pump(lambda: not self.w.history.loading and self.w.history.table.rowCount() == 1))
        self.assertEqual(self.w.history.table.item(0, 3).text(), "143")

    def test_check_button(self):
        script = self.root / "check.sh"
        script.write_text("#!/bin/sh\necho import check ok\nexit 0\n")
        script.chmod(0o755)
        self.c.runner.check_command = [str(script)]
        self.w.check_btn.click()
        self.assertTrue(pump(lambda: "Check: exit 0" in self.w.state.text()))
        self.assertIn("import check ok", self.w.run_page.log.toPlainText())

    def test_files_page_without_a_list(self):
        self.assertIn("No checksum list", self.w.files.info.text())
        self.assertIn(str(self.c.paths.checksums), self.w.files.info.text())
        self.assertFalse(self.w.files.full_btn.isEnabled())

    def test_saves_page(self):
        s = self.c.paths.saves / "title.gamesave"
        s.mkdir(parents=True)
        (s / "x.sav").write_bytes(b"1")
        self.w.saves.refresh()
        self.w.saves.backup_btn.click()
        self.assertEqual(self.w.saves.backups.topLevelItemCount(), 1)
        self.assertIn("Backed up", self.w.saves.status.text())


if __name__ == "__main__":
    unittest.main()
