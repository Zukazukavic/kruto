"""The player layout, using only a temporary home and fixture commands."""

import json
import os
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import TempHome, close_window, wait_for
from PySide6 import QtWidgets
from nativ64_launcher import gui

APP = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])


class SimpleWindow(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
        self.core_, _ = self.core()
        self.w = gui.MainWindow(self.core_)

    def tearDown(self):
        self.close(self.w)
        super().tearDown()

    def close(self, window):
        self.assertTrue(wait_for(lambda: (APP.processEvents(), not window.history.loading)[1]))
        close_window(window)

    def test_tabs_keep_player_controls_reachable(self):
        settings = self.w.settings
        tabs = settings.tabs
        labels = [tabs.tabText(i) for i in range(tabs.count())]
        self.assertEqual(labels, ["Graphics", "Display", "Controls", "Sound and game", "Profiles", "Advanced", "Developer"])
        def on_tab(widget, label):
            return tabs.widget(labels.index(label)).isAncestorOf(widget)
        for sid, tab in [("card", "Graphics"), ("NATIV64_WINDOW", "Display"),
                         ("NATIV64_PAD_PREFERRED", "Controls"), ("LARP_DSP_GAIN", "Sound and game"),
                         ("NATIV64_CHEATS", "Sound and game"), ("hang-watch", "Advanced")]:
            self.assertTrue(on_tab(settings.combos[sid], tab), sid)
        self.assertTrue(on_tab(settings.extra, "Advanced"))
        self.assertTrue(on_tab(settings.load_btn, "Profiles"))
        # Once developer-only: the way back to defaults and what the next run changes.
        self.assertTrue(on_tab(settings.defaults_btn, "Profiles") and not settings.defaults_btn.isHidden())
        self.assertTrue(on_tab(settings.diff, "Advanced") and not settings.diff.isHidden())
        self.assertNotIn("(default)", settings.combos["card"].currentText())
        self.assertEqual(json.loads(self.paths.own_settings.read_text()), {"values": {}, "extra": "", "engine": "larp"},
                         "only the engine the test chose")

    def test_graphics_sections_follow_selected_options(self):
        page = self.w.settings
        def shown(sid):
            return page.combos[sid].isVisibleTo(page.tabs.widget(0))
        self.assertFalse(shown("LARP_DLSS_PRESET"))
        self.assertFalse(shown("LARP_FSR_AUTO_EXPOSURE"))
        self.assertFalse(shown("LARP_HUD_SCALE"))
        self.core_.store.set_many({"LARP_UPSCALER": "fsr4", "LARP_RESOLUTION": "3440x1440"})
        page.refresh()
        self.assertTrue(shown("LARP_FSR_AUTO_EXPOSURE"))
        self.assertTrue(shown("LARP_HUD_SCALE"))
        self.core_.store.set("LARP_UPSCALER", "dlss")
        page.refresh()
        self.assertTrue(shown("LARP_DLSS_PRESET"))
        self.assertFalse(shown("LARP_FSR_AUTO_EXPOSURE"))

    def test_profile_description_and_extra_line_errors_are_visible_without_diff(self):
        page = self.w.settings
        page.preset.setCurrentIndex(page.preset.findData("AMD 1440p FSR"))
        self.assertIn("FSR 4 (experimental)", page.profile_about.text())
        self.assertNotIn("never run", page.preset.currentData(gui.Qt.ItemDataRole.ToolTipRole))
        self.core_.store.set_many({}, extra="typo")
        page.refresh()
        self.assertIn("typo", page.errors.text())

    def test_play_profile_list_tracks_settings_save_load_and_delete(self):
        page, row = self.w.settings, self.w.run_page.profiles

        def entries(combo):
            return [(combo.itemText(i), combo.itemData(i)) for i in range(combo.count())]

        self.assertEqual(entries(row.preset), entries(page.preset))
        self.assertIn(("AMD diagnostics (built-in)", "AMD diagnostics"), entries(row.preset))
        with patch.object(QtWidgets.QInputDialog, "getText", return_value=("My preset", True)):
            page.save_btn.click()
        self.assertEqual(entries(row.preset), entries(page.preset))
        self.assertEqual(row.preset.currentText(), "My preset")
        self.assertEqual(row.current.text(), "Current: Custom", "saving does not load")
        row.load_btn.click()
        self.assertEqual(row.current.text(), "Current: My preset")
        with patch.object(QtWidgets.QMessageBox, "question", return_value=QtWidgets.QMessageBox.StandardButton.Yes):
            page.del_btn.click()
        self.assertEqual(entries(row.preset), entries(page.preset))
        self.assertEqual(row.preset.findData("My preset"), -1)
        self.assertEqual(row.current.text(), "Current: Custom")

    def test_long_preset_name_does_not_widen_play(self):
        name = "My settings " * 40 + "v2"
        self.core_.presets.save(name, {})
        self.core_.load_preset(name)
        self.w.settings.refresh()
        row = self.w.run_page.profiles
        row.preset.setCurrentIndex(row.preset.findData(name))
        self.w.show()
        APP.processEvents()
        self.assertLessEqual(self.w.width(), gui.PLAYER_SIZE[0])
        self.assertLess(len(row.current.text()), len(name))
        self.assertIn(name, row.current.toolTip())

    def test_play_load_applies_settings_load_environment(self):
        row, page = self.w.run_page.profiles, self.w.settings
        name = "AMD 1440p FSR"
        page.preset.setCurrentIndex(page.preset.findData(name))
        self.assertEqual(row.preset.currentData(), name)
        page.load_btn.click()
        expected = self.core_.compose().environ({})
        self.assertEqual(expected["LARP_UPSCALER"], "fsr4")
        self.core_.store.defaults()
        page.refresh()
        self.assertNotEqual(self.core_.compose().environ({}), expected)
        row.load_btn.click()
        self.assertEqual(self.core_.compose().environ({}), expected)
        self.assertEqual(page.combos["card"].currentData(), "amd")
        self.assertEqual(row.current.text(), f"Current: {name}")

    def test_current_profile_survives_restart_until_game_settings_change(self):
        name = "NVIDIA 1080p"
        self.core_.load_preset(name)
        self.core_.store.set_ui("some_ui_preference", True)
        self.core_.store.set("card", "nvidia")  # Already pinned by the profile.
        window = gui.MainWindow(self.core_)
        try:
            row = window.run_page.profiles
            self.assertEqual(row.current.text(), f"Current: {name}")
            self.assertEqual(row.preset.currentData(), name)
            choice = window.settings.combos["NATIV64_WINDOW"]
            choice.setCurrentIndex(choice.findData("windowed"))
            self.assertEqual(row.current.text(), "Current: Custom")
            self.assertIsNone(self.core_.store.own().loaded_profile)
        finally:
            self.close(window)

    def test_mismatch_previews_selected_vendor_without_applying(self):
        row, page = self.w.run_page.profiles, self.w.settings
        self.core_.load_preset("NVIDIA 1440p")
        page.refresh()
        row.preset.setCurrentIndex(row.preset.findData("AMD 1440p FSR"))
        self.assertEqual(page.preset.currentData(), "AMD 1440p FSR")
        self.assertEqual(row.current.text(), "Current: NVIDIA 1440p")
        self.assertEqual(row.warning.text(), "Load switches NVIDIA to AMD.")
        self.assertTrue(page.profile_about.text().startswith(row.about.text()))
        self.assertIn("FSR 4 (experimental)", row.about.text())
        row.load_btn.click()
        self.assertFalse(row.warning.text())
        # A user preset shadows the built-in; its name isn't a vendor hint.
        self.core_.presets.save("AMD 1440p FSR", {"values": {"card": "nvidia"}})
        page.refresh()
        self.assertEqual(row.warning.text(), "Load switches AMD to NVIDIA.")
        self.assertNotIn("FSR", row.about.text())

    def test_old_settings_remain_intact_and_show_custom(self):
        path = self.paths.own_settings
        path.parent.mkdir(parents=True, exist_ok=True)
        old = json.dumps({"values": {"card": "amd"}, "extra": "FOO=1"})
        path.write_text(old)
        self.w.settings.refresh()
        self.assertEqual(self.w.run_page.profiles.current.text(), "Current: Custom")
        self.assertEqual(self.w.settings.combos["card"].currentData(), "amd")
        self.assertEqual(self.w.settings.extra.text(), "FOO=1")
        self.assertEqual(path.read_text(), old)

    def test_play_opens_first_with_readiness_and_a_folded_log(self):
        page = self.w.run_page
        self.assertIs(self.w.tabs.currentWidget(), page)
        self.assertEqual(self.w.tabs.tabText(0), "Play")
        self.assertEqual([self.w.tabs.tabText(i) for i in range(self.w.tabs.count())],
                         ["Play", "Graphics", "Wrapper", "Settings",
                          "Prepare", "History", "Saves", "Help"])
        self.assertEqual(self.w.page_title.text(), "Play")
        page.shader_details.click()
        self.assertIs(self.w.tabs.currentWidget(), self.w.prepare_page)
        self.assertEqual(self.w.page_title.text(), "Prepare")
        self.w.tabs.setCurrentWidget(page)
        self.assertIn("First run?", page.summary.text())
        self.assertEqual(page.badges["Game files"].frameShape(), QtWidgets.QFrame.Shape.NoFrame)
        self.assertNotEqual(page.badges["Game files"].styleSheet(), page.badges["Controller"].styleSheet())
        self.assertIn("MicrosoftGame.config", page.game.text())
        self.assertFalse(self.w.play_btn.isEnabled())
        self.assertFalse(self.w.prepare_page.start_btn.isEnabled())
        self.assertIn("No NVIDIA or AMD", page.card_note.text())
        self.assertIn("game folder", page.shaders.text())
        self.assertIn("Automatic", page.controller.text())
        self.assertEqual(page.badges["Game files"].text(), "missing")
        self.assertEqual(page.badges["Shaders"].text(), "later")
        self.assertTrue(page.log.isHidden())
        page.log_toggle.click()
        self.assertFalse(page.log.isHidden())
        self.assertEqual(self.w.tabs.indexOf(self.w.files), -1)

    def test_title_file_check_and_recheck_before_actions(self):
        from unittest.mock import patch
        game = self.paths.game
        config = game / "MICROSOFTGAME.CONFIG"
        config.write_text("<Game>")
        self.assertFalse(self.core_.title_files()[0])
        config.write_text('<Game><ExecutableList><Executable Name="test.exe"/></ExecutableList></Game>')
        self.assertIn("test.exe", self.core_.title_files()[1])
        (game / "test.exe").touch()
        self.w.run_page.recheck.click()
        self.assertTrue(self.w.play_btn.isEnabled())
        self.assertEqual(self.w.run_page.badges["Game files"].text(), "ok")
        self.assertTrue(self.w.prepare_page.start_btn.isEnabled())
        self.assertIn("Not prepared", self.w.run_page.shaders.text())
        game.rename(game.with_name("unmounted"))
        with patch.object(self.core_, "play") as play, patch.object(self.core_, "prepare") as prepare:
            self.w.play()
            self.w.prepare()
            play.assert_not_called()
            prepare.assert_not_called()
        self.assertIn("mounted", self.w.run_page.game.text())
        self.assertFalse(self.w.play_btn.isEnabled())

    def test_card_picker_pins_and_returns_to_automatic_in_both_places(self):
        card = self.w.run_page.card
        settings = self.w.settings.combos["card"]
        self.assertTrue(card.currentText().startswith("Automatic:"))
        card.setCurrentIndex(card.findData("amd"))
        card.activated.emit(card.currentIndex())
        self.assertEqual(self.core_.store.own().values["card"], "amd")
        self.assertEqual(settings.currentData(), "amd")
        self.assertIn("No AMD card matched", self.w.run_page.card_note.text())
        settings.setCurrentIndex(0)
        settings.activated.emit(0)
        self.assertNotIn("card", self.core_.store.own().values)
        self.assertTrue(card.currentText().startswith("Automatic:"))

    def test_files_tab_with_a_list(self):
        self.paths.checksums.parent.mkdir(parents=True)
        self.paths.checksums.touch()
        window = gui.MainWindow(self.core_)
        try:
            self.assertNotEqual(window.tabs.indexOf(window.files), -1)
        finally:
            self.close(window)

    def test_sidebar_switches_pages_and_skips_group_headings(self):
        nav = self.w.tabs.nav
        headings = [nav.item(r).text() for r in range(nav.count()) if not nav.item(r).flags()]
        self.assertEqual(headings, ["Launch", "Maintenance", "About"])
        row = next(r for r in range(nav.count()) if nav.item(r).text() == "Saves")
        nav.setCurrentRow(row)
        self.assertIs(self.w.tabs.currentWidget(), self.w.saves)
        self.w.tabs.setCurrentWidget(self.w.settings)
        self.assertEqual(nav.currentItem().text(), "Settings")
        self.assertEqual(self.w.pill.text(), "Stopped")
        self.assertEqual(self.w.run_page.headline.text(), "Not ready yet")

    def test_report_card_zips_the_latest_run(self):
        page = self.w.run_page
        page.zip_btn.click()
        self.assertIn("No run yet", page.zip_result.text())
        run = self.paths.state / "nativ64-run-zip"
        run.mkdir(parents=True, exist_ok=True)
        (run / "title.log").write_text("exit 0\n")
        page.zip_btn.click()
        self.assertIn("nativ64-run-zip-logs.zip", page.zip_result.text())
        self.assertTrue((self.paths.state / "nativ64-run-zip-logs.zip").is_file())
        self.assertEqual(page.folder_path, str(self.paths.state))

    def test_play_shows_latest_history_without_starting_a_run(self):
        run = self.paths.state / "nativ64-run-test"
        run.mkdir(parents=True, exist_ok=True)
        (run / "title.log").write_text("2026-01-03T12:00:00Z mock run output 20.0 fps, 50.0 ms/frame\nexit 0\n")
        self.w.history.reload()
        self.assertTrue(wait_for(lambda: (APP.processEvents(), not self.w.history.loading)[1]))
        self.assertIn("Last run: 2026-01-", self.w.run_page.summary.text())
        self.assertIn("closed, 20.0 fps average", self.w.run_page.summary.text())
        self.assertEqual(self.w.run_page.folder_path, str(run))
        self.w.run_page.log_toggle.click()
        self.assertIn("mock run output", self.w.run_page.log.toPlainText())

    def test_card_mismatch_can_be_fixed_without_pinning_the_sole_vendor(self):
        from nativ64_launcher.cards import Device
        self.paths.detected.devices = [Device("amd", "addr", True, "AMD", "AMD", False, 0)]
        self.core_.table.by_id("card").default = "amd"
        self.core_.store.set("card", "nvidia")
        self.w.settings.refresh()
        page = self.w.run_page
        self.assertIn("only AMD", page.card_note.text())
        self.assertFalse(page.use_auto.isHidden())
        page.use_auto.click()
        self.assertNotIn("card", self.core_.store.own().values)
        self.assertTrue(page.use_auto.isHidden())

    def test_refused_run_keeps_the_reason_after_dismissing_the_dialog(self):
        from unittest.mock import patch
        with (patch.object(self.core_, "title_files", return_value=(True, str(self.paths.game))),
              patch.object(self.core_, "play", side_effect=gui.RunError("Runner not installed")),
              patch.object(gui.QtWidgets.QMessageBox, "warning")):
            self.w.play()
        self.w.tick()
        self.assertIn("Runner not installed", self.w.state.text())
