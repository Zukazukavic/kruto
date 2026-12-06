"""Saves (backup, restore) and the game-file checks, in temporary folders."""

import hashlib
import threading
import unittest

from helpers import TempHome

from nativ64_launcher import checksums, saves


class Saves(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
        root = self.paths.saves
        (root / "title" / "settings:").mkdir(parents=True)
        (root / "title" / "settings:" / "settings.xml").write_text("one")
        (root / "title.gamesave").mkdir()
        (root / "title.gamesave" / "a.sav").write_bytes(b"save-1")

    def test_listing_and_backup(self):
        names = [e.path for e in saves.listing(self.paths.saves)]
        self.assertIn("title.gamesave/a.sav", names)
        b = saves.backup(self.paths.saves, self.paths.backups)
        self.assertEqual(b.parent, self.paths.backups)
        self.assertEqual((b / "title.gamesave" / "a.sav").read_bytes(), b"save-1")
        self.assertNotIn("backups", [e.path for e in saves.listing(self.paths.saves)])
        b2 = saves.backup(self.paths.saves, self.paths.backups)
        self.assertNotEqual(b, b2)
        self.assertFalse((b2 / "backups").exists(), "a backup never holds the backups")
        self.assertEqual(len(saves.list_backups(self.paths.backups)), 2)

    def test_restore_backs_up_first_and_replaces(self):
        b = saves.backup(self.paths.saves, self.paths.backups)
        (self.paths.saves / "title.gamesave" / "a.sav").write_bytes(b"save-2")
        (self.paths.saves / "new-thing").write_text("x")
        before = saves.restore(self.paths.saves, self.paths.backups, b, lambda: False)
        self.assertEqual((self.paths.saves / "title.gamesave" / "a.sav").read_bytes(), b"save-1")
        self.assertFalse((self.paths.saves / "new-thing").exists())
        self.assertEqual((before / "title.gamesave" / "a.sav").read_bytes(), b"save-2")
        self.assertTrue((before / "new-thing").exists())
        self.assertEqual(sorted(p.name for p in self.paths.saves.iterdir()),
                         ["backups", "title", "title.gamesave"])

    def test_restore_refused_while_a_run_is_up(self):
        b = saves.backup(self.paths.saves, self.paths.backups)
        (self.paths.saves / "title.gamesave" / "a.sav").write_bytes(b"save-2")
        with self.assertRaises(saves.RestoreRefused):
            saves.restore(self.paths.saves, self.paths.backups, b, lambda: True)
        self.assertEqual((self.paths.saves / "title.gamesave" / "a.sav").read_bytes(), b"save-2")
        self.assertEqual(len(saves.list_backups(self.paths.backups)), 1)

    def test_restore_takes_only_backups(self):
        with self.assertRaises(saves.RestoreRefused):
            saves.restore(self.paths.saves, self.paths.backups, self.root, lambda: False)


class Files(TempHome):
    def setUp(self):
        super().setUp()
        self.game = self.fake_game()
        (self.game / "sub").mkdir()
        self.files = {"a.bin": b"alpha", "sub/b.dll": b"beta" * 1000, "c.rpf": b"gamma"}
        for name, data in self.files.items():
            (self.game / name).write_bytes(data)

    def write_list(self, extra=""):
        lines = ["# a comment", ""]
        for name, data in self.files.items():
            lines.append(f"{hashlib.sha256(data).hexdigest()} {len(data)} {name.replace('/', chr(92))}")
        path = self.root / "list.txt"
        path.write_text("\n".join(lines) + "\n" + extra)
        return path

    def test_parse(self):
        entries, errors = checksums.parse(self.write_list("nonsense line\n" + "0" * 64 + " 1 ../escape\n"))
        self.assertEqual([e.path for e in entries], ["a.bin", "sub/b.dll", "c.rpf"])
        self.assertEqual(len(errors), 2)

    def test_quick_and_full(self):
        entries, _ = checksums.parse(self.write_list())
        self.assertTrue(all(r.status == "ok" for r in checksums.quick(self.game, entries)))
        (self.game / "c.rpf").write_bytes(b"gammA")  # same size, other bytes
        (self.game / "a.bin").unlink()
        quick = {r.path: r.status for r in checksums.quick(self.game, entries)}
        self.assertEqual(quick, {"a.bin": "missing", "sub/b.dll": "ok", "c.rpf": "ok"})
        seen = []
        full = checksums.full(self.game, entries, lambda d, t, p: seen.append((d, t)))
        self.assertEqual({r.path: r.status for r in full}, {"a.bin": "missing", "sub/b.dll": "ok", "c.rpf": "hash"})
        self.assertEqual(seen[-1][0], seen[-1][1])
        self.assertIn("1 missing, 1 hash", checksums.summary(full, len(entries)))

    def test_cancel(self):
        entries, _ = checksums.parse(self.write_list())
        stop = threading.Event()
        stop.set()
        self.assertEqual(checksums.full(self.game, entries, None, stop), [])


if __name__ == "__main__":
    unittest.main()
