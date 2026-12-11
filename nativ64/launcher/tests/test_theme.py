"""The stylesheet's drawn arrows: a styled ::drop-down hides Qt's own, so these must be there."""

import os
import tempfile
import unittest
from pathlib import Path

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from PySide6 import QtGui, QtWidgets  # noqa: E402

from nativ64_launcher import theme  # noqa: E402

APP = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])


class Arrows(unittest.TestCase):
    def test_each_arrow_is_drawn_at_1x_and_2x_and_named_in_the_stylesheet(self):
        with tempfile.TemporaryDirectory() as d:
            img = theme.arrow_images(Path(d))
            self.assertEqual(set(img), set(theme.ARROWS))
            for name, path in img.items():
                one, two = QtGui.QImage(path), QtGui.QImage(path.replace(".png", "@2x.png"))
                self.assertEqual((one.width(), one.height()), (12, 8), name)
                self.assertEqual((two.width(), two.height()), (24, 16), name)
                self.assertTrue(any(one.pixelColor(x, y).alpha() for x in range(12) for y in range(8)), name)
            style = theme.arrow_style(img)
            self.assertIn(f'QComboBox::down-arrow {{ image: url("{img["down"]}")', style)
            self.assertIn("QToolButton::menu-arrow", style)

    def test_the_applied_stylesheet_carries_the_arrows(self):
        theme.apply(APP)
        self.assertIn("QComboBox::down-arrow", APP.styleSheet())
        path = APP.styleSheet().split('QComboBox::down-arrow { image: url("')[1].split('")')[0]
        self.assertTrue(Path(path).is_file())


if __name__ == "__main__":
    unittest.main()
