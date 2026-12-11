"""Import and scan fixtures. The round trip runs when the checkout's runner is built."""

import errno
import io
import os
import time
import struct
import shutil
import subprocess
import sys
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

from helpers import TempHome
from nativ64_launcher import cli, larp_saves, saves
from nativ64_launcher.larp_saves import Importer, Row, deep, resolve
from nativ64_launcher.paths import REPO_DIR

ID = 'A0B1C2D3'
USER = '0009000000000001'
REL = Path(USER, '~none', '^slot.sav')


def fixture(data, title=ID):
    p = data / title / 'saves'
    old = p / USER / 'default/Slot'
    old.mkdir(parents=True)
    (old / '.display').write_text('Slot One')
    (old / 'A%2EB').write_bytes(b'hi\xff')
    return p


class ImportTests(TempHome):
    def setUp(self):
        super().setUp()
        self.with_xdg()
        self.enterContext(patch.dict(os.environ, self.env, clear=True))
        self.app, _ = self.core()
        (self.paths.game / 'MicrosoftGame.Config').write_text(
            f'<Game><TitleId>{ID}</TitleId><ExecutableList><Executable Name="SomeGame.exe"/></ExecutableList></Game>')
        self.fake_larp_binary("#!/bin/sh\nprintf 'larp-import-4\\0'\n")
        self.imp = Importer(self.app)
        self.src = fixture(self.root / 'install/data')
        self.target = self.paths.saves / 'SomeGame.gamesave' / REL

    def test_destination_matches_extra_environment(self):
        base = self.root / 'save-drive'
        with patch.object(self.app.store, 'extra', return_value=f'XDG_DATA_HOME={base}'):
            imp = Importer(self.app)
        with patch.object(imp, 'convert', return_value=[]):
            ok, report = imp.run(self.src, dry_run=True)
        self.assertTrue(ok)
        self.assertIn(str(base / 'nativ64/SomeGame.gamesave'), report)

    def test_resolve_all_roots_and_refuse_wrong_title(self):
        for p in (self.src, *list(self.src.parents)[:3]):
            self.assertEqual(resolve(p, ID), self.src)
        with self.assertRaisesRegex(ValueError, 'Wrong title ID'):
            resolve(self.src, '11111111')
        prefix = self.root / 'wine'
        s = fixture(prefix / 'drive_c/users/user/AppData/Local/larp/data')
        self.assertEqual(resolve(prefix, ID), s)
        fixture(prefix / 'drive_c/users/other/AppData/Local/larp/data')
        with self.assertRaisesRegex(ValueError, 'Multiple users'):
            resolve(prefix, ID)

    def test_known_paths_extra_steam_library_and_dedup(self):
        steam = self.home / '.steam/steam/steamapps'
        steam.mkdir(parents=True)
        lib = self.root / 'Extra Library'
        (steam / 'libraryfolders.vdf').write_text(f'"libraryfolders" {{ "5" {{ "path" "{lib}" }} }}')
        prefix = lib / 'steamapps/compatdata/1234/pfx'
        suffix = 'drive_c/users/user/AppData/Local/larp/data'
        proton = fixture(prefix / suffix)
        bottle = fixture(self.home / '.local/share/bottles/bottles/test' / suffix)
        (self.home / '.wine').symlink_to(self.home / '.local/share/bottles/bottles/test')
        with patch.dict(os.environ, {'LARP_DATA_DIR': str(self.src.parent.parent), 'WINEPREFIX': ''}), \
             patch.object(self.imp, 'convert', return_value=[Row('Slot', REL, 3, '')]):
            hits = list(self.imp.discover())
        self.assertEqual(len(hits), 3)
        self.assertEqual({h.path for h in hits}, {proton, bottle, self.src})
        self.assertEqual({h.kind for h in hits}, {'LARP_DATA_DIR', 'Proton 1234', 'Bottles'})

    def test_deep_bounds_cancel_and_skip_errors(self):
        beside = self.src.parents[2]
        (beside / 'bin').mkdir()
        (beside / 'bin/larp.exe').touch()
        (beside / 'loop').symlink_to(beside)
        blocked = self.root / 'unreadable'
        fixture(blocked / 'larp/data')
        fixture(self.root / 'other/data')  # no bin/larp.exe
        fixture(self.root / 'wrong/larp/data', '12345678')
        fixture(self.root / '.cache/larp/data')
        fixture(self.paths.saves / 'larp/data')
        empty = fixture(self.root / 'bad/larp/data')
        scan = os.scandir

        def scandir(path):
            if path == blocked:
                raise PermissionError('unreadable fixture')
            return scan(path)

        def inspect(p, **kw):
            return [Row('Slot', REL, 50, 'bad save' if p == empty else '')]

        with patch.object(os, 'scandir', side_effect=scandir), patch.object(self.imp, 'convert', side_effect=inspect):
            progress = []
            hits = list(self.imp.discover(True, progress.append, roots=[self.root, beside]))
            failed = next(h for h in hits if h.path == empty)
            self.assertEqual((failed.count, failed.newest), (0, 0))
            self.assertIn('bad save', failed.description())
            self.assertEqual([(h.kind, h.path, h.count, h.newest) for h in hits if not h.problems], [('beside larp', self.src, 1, 50)])
            self.assertTrue(progress)
            self.assertEqual(list(deep([self.root], self.paths.saves, ID, lambda _: None, lambda: True)), [])

    def test_import_cannot_change_controller_setting(self):
        err = io.StringIO()
        with redirect_stderr(err), self.assertRaises(SystemExit) as failure:
            cli.main(['--import-saves', '--scan-deep', '--controller', 'auto'], core=self.app)
        self.assertEqual(failure.exception.code, 2)
        self.assertIn('import saves separately from changing settings', err.getvalue())

    def test_outdated_converter_is_not_an_empty_scan(self):
        self.fake_larp_binary("#!/bin/sh\nprintf 'larp-import-3\\0'\n")
        out = io.StringIO()
        self.assertEqual(cli.main(['--import-saves'], core=self.app, out=out, err=out), 1)
        self.assertIn('broken save converter', out.getvalue())
        self.assertNotIn('No readable saves', out.getvalue())
        with self.assertRaisesRegex(ValueError, 'Unexpected save converter output'):
            self.imp.convert(self.src)

    def test_cancel_reaps_in_progress_converter(self):
        marker = self.root / 'pid'
        self.fake_larp_binary(f'#!/bin/sh\necho $$ > {marker}\nexec sleep 60\n')
        start = time.monotonic()
        with self.assertRaisesRegex(ValueError, 'Cancelled'):
            self.imp.convert(self.src, cancelled=marker.exists)
        self.assertLess(time.monotonic() - start, 5)
        with self.assertRaises(ProcessLookupError):
            os.kill(int(marker.read_text()), 0)

    def test_deep_yields_before_reading_all_siblings(self):
        root = self.root / 'wide'
        fixture(root / 'larp/data')
        opened = []
        scandir = os.scandir
        def observed(path):
            opened.append(path)
            return scandir(path)
        with patch.object(os, 'scandir', side_effect=observed):
            walker = deep([root], self.paths.saves, ID, lambda _: None, lambda: False)
            next(walker)
            # Directory iterators remain open down the path, not a pending list of siblings.
            self.assertTrue(any(os.readlink(p) == str(root) for p in Path('/proc/self/fd').glob('*') if p.exists()))
            walker.close()

    def test_only_windows_mounts_added_as_extra_roots(self):
        mounts = '\n'.join(f'12 1 4:3 / /vol/{kind}\\040drive rw - {kind} /dev/disk rw'
                           for kind in ('ntfs', 'ntfs3', 'fuseblk', 'ext4'))
        with patch.object(Path, 'read_text', return_value=mounts), patch.dict(os.environ, {'USER': 'tester'}):
            roots = larp_saves.scan_roots(self.home)
        self.assertEqual(roots, [self.home, Path('/mnt'), Path('/media'), Path('/run/media/tester'),
                                 Path('/vol/ntfs drive'), Path('/vol/ntfs3 drive'), Path('/vol/fuseblk drive')])

    def test_no_import_while_the_native_title_is_running(self):
        with patch.object(self.app, 'run_up', return_value=True):
            with self.assertRaisesRegex(ValueError, 'Close the running title'):
                self.imp.run(self.src)
        self.assertFalse(self.paths.saves.exists())

    def staged(self, src, stage, **kw):
        (stage / REL).parent.mkdir(parents=True)
        (stage / REL).write_bytes(b'new')
        return [Row('ok', REL, 1, '')]

    def test_failure_does_not_replace_or_install_without_backup(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'keep')

        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(saves, 'backup_name', side_effect=OSError('full')):
            ok, report = self.imp.run(self.src, overwrite=True)
            self.assertFalse(ok)
            self.assertIn('full', report)
        self.assertEqual(self.target.read_bytes(), b'keep')

    def test_without_a_choice_the_default_provider_gets_the_titles_id(self):
        with patch.object(self.imp, 'convert', return_value=[Row('Slot', REL, 1, '')]) as convert:
            self.imp.run(self.src, dry_run=True)
        self.assertEqual(convert.call_args.kwargs['config'], [f'default=00000000-0000-0000-0000-0000{ID.lower()}'])
        with patch.object(self.imp, 'convert', return_value=[Row('Slot', REL, 1, '')]) as convert:
            self.imp.run(self.src, dry_run=True, config=['~none'])
        self.assertEqual(convert.call_args.kwargs['config'], ['~none'])

    def test_preflight_error_aborts_every_slot(self):
        rows = [Row('ok', REL, 1, ''), Row('bad', Path(), 0, 'bad manifest')]
        with patch.object(self.imp, 'convert', return_value=rows):
            ok, report = self.imp.run(self.src)
        self.assertFalse(ok)
        self.assertIn('Preflight failed', report)
        self.assertFalse(self.target.exists())

    def test_failed_publication_keeps_entire_old_set_and_reports_workspace(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        other = REL.with_name('other.sav')
        def convert(src, stage, **kw):
            (stage / REL).parent.mkdir(parents=True)
            for rel in (REL, other):
                (stage / rel).write_bytes(b'new')
            return [Row(str(rel), rel, 0, '') for rel in (REL, other)]
        publish = larp_saves.tx.publish
        def fail(work, src, *rest):
            if src == 'next':
                raise OSError('full')
            publish(work, src, *rest)
        with patch.object(self.imp, 'convert', side_effect=convert), patch.object(larp_saves.tx, 'publish', fail):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        self.assertIn(str(saves.pending_imports(self.paths.saves)[0]), report)
        self.assertEqual(self.target.read_bytes(), b'old')
        self.assertFalse(self.target.with_name('other.sav').exists())

    def test_destination_swap_at_exchange_retains_both_trees(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        publish = larp_saves.tx.publish
        def swap(work, src, *rest):
            if src == 'next':
                self.imp.destination.rename(self.root / 'moved')
                self.target.parent.mkdir(parents=True)
                self.target.write_bytes(b'external restore')
            publish(work, src, *rest)
        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(larp_saves.tx, 'publish', side_effect=swap):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        work, = saves.pending_imports(self.paths.saves)
        for path in (work / 'next', self.imp.destination):
            self.assertIn(str(path), report)
        self.assertEqual((work / 'next' / REL).read_bytes(), b'external restore')
        self.assertEqual(self.target.read_bytes(), b'new')
        self.assertEqual((self.root / 'moved' / REL).read_bytes(), b'old')

    def test_final_backup_move_failure_names_workspace_not_restore(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        publish = larp_saves.tx.publish
        def fail(work, src, parent, dst, exists):
            if src == 'prior' and not dst.startswith('.'):
                raise OSError('final move failed')
            publish(work, src, parent, dst, exists)
        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(larp_saves.tx, 'publish', fail):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        work, = saves.pending_imports(self.paths.saves)
        self.assertIn(f'New saves installed. Previous saves kept in workspace {work}', report)
        self.assertNotIn('Backup available to Restore', report)
        self.assertEqual((work / 'prior' / self.imp.destination.name / REL).read_bytes(), b'old')
        self.assertEqual(self.target.read_bytes(), b'new')
        self.assertFalse(saves.list_backups(self.paths.backups))

    def test_backup_retains_original_directory_and_file_identity(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        before = self.imp.destination.stat(), self.target.stat()
        with patch.object(self.imp, 'convert', side_effect=self.staged):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertTrue(ok, report)
        backup, = saves.list_backups(self.paths.backups)
        tree = backup[0] / self.imp.destination.name
        self.assertTrue(os.path.samestat(before[0], tree.stat()))
        self.assertTrue(os.path.samestat(before[1], (tree / REL).stat()))

    def test_separate_backup_mount_copies_snapshot_and_retains_original(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        original = self.target.stat()
        # Same mount ID, but the real directory move reports EXDEV (subvolume).
        publish = larp_saves.tx.publish
        def boundary(work, src, parent, dst, exists):
            if larp_saves.tx.fdpath(parent).readlink() == self.paths.backups:
                raise OSError(errno.EXDEV, 'cross-device rename')
            return publish(work, src, parent, dst, exists)
        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(larp_saves.tx, 'publish', boundary):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertTrue(ok, report)
        backup, = saves.list_backups(self.paths.backups)
        tree, = self.paths.saves.glob('.import-original-*')
        self.assertIn(str(tree), report)
        self.assertTrue(os.path.samestat(original, (tree / REL).stat()))
        self.assertEqual((backup[0] / self.imp.destination.name / REL).read_bytes(), b'old')

    def test_retention_failure_reports_both_copy_and_workspace(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        publish = larp_saves.tx.publish
        def fail(work, src, parent, dst, exists):
            if dst.startswith('.partial-'):
                raise OSError(errno.EXDEV, 'separate backup mount')
            if dst.startswith('.import-original-'):
                raise OSError('injected move failure')
            publish(work, src, parent, dst, exists)
        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(larp_saves.tx, 'publish', fail):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        work, = saves.pending_imports(self.paths.saves)
        backup, = saves.list_backups(self.paths.backups)
        self.assertIn(f'Previous saves kept in workspace {work}', report)
        self.assertIn(f'Backup available to Restore: {backup[0]}', report)
        self.assertEqual((work / 'next' / REL).read_bytes(), b'old')
        self.assertEqual((backup[0] / self.imp.destination.name / REL).read_bytes(), b'old')

    def test_unwritable_backups_leave_live_title_unchanged(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        before = self.target.stat()
        self.paths.backups.mkdir(mode=0o500)
        if os.access(self.paths.backups, os.W_OK):
            self.skipTest('requires enforcement of directory permissions')
        with patch.object(self.imp, 'convert', side_effect=self.staged):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok, report)
        self.assertIn('No saves installed', report)
        self.assertTrue(os.path.samestat(self.target.stat(), before))
        self.assertEqual(self.target.read_bytes(), b'old')
        self.assertFalse(saves.pending_imports(self.paths.saves))

    def test_sibling_mount_is_rejected_before_publication(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        nested = self.paths.saves / 'sibling/mounted'
        nested.mkdir(parents=True)
        mount = larp_saves.tx.mount_id
        def separate(fd):
            return 'other' if larp_saves.tx.fdpath(fd).readlink() == nested else mount(fd)
        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(larp_saves.tx, 'mount_id', separate):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        self.assertIn('Mount inside destination', report)
        self.assertEqual(self.target.read_bytes(), b'old')

    def test_backup_cannot_point_inside_prefix_or_copied_sibling(self):
        tx = larp_saves.tx
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        self.paths.backups.mkdir()
        prefix = self.root / 'wine'
        source = fixture(prefix / 'drive_c/users/user/AppData/Local/larp/data')
        external = self.root / 'linked-config'
        (source / USER / 'default').rename(external)
        (source / USER / 'default').symlink_to(external)
        sibling = self.paths.saves / 'sibling'
        # Same filesystem coordinates that a bind mount of either location
        # would expose. No need to traverse the rest of the prefix to find it.
        for tree in (prefix, sibling, external):
            inner = tree / 'unvisited/nested'
            inner.mkdir(parents=True)
            mounts = tx.mount_table()
            with tx.opened(inner, tx.DIR) as fd:
                dev, at = tx.storage_location(fd, mounts)
            mounts['extra'] = dev, at, self.paths.backups
            mount = tx.mount_id
            def separate(fd):
                return 'extra' if tx.fdpath(fd).readlink() == self.paths.backups else mount(fd)
            with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(tx, 'mount_id', separate), \
                    patch.object(tx, 'mount_table', return_value=mounts), patch.object(tx, 'publish', wraps=tx.publish) as rename, \
                    patch.object(os, 'mkdir', wraps=os.mkdir) as mkdir:
                ok, report = self.imp.run(prefix, overwrite=True)
            self.assertFalse(ok, report)
            self.assertIn('overlap', report)
            self.assertFalse(any(str(arg).startswith('.partial-') for c in [*rename.call_args_list, *mkdir.call_args_list] for arg in c.args))
            self.assertEqual(self.target.read_bytes(), b'old')

    def test_cancel_between_chunks_of_native_staged_and_backup_files(self):
        size = 4 << 20
        self.target.parent.mkdir(parents=True)
        for phase in ('native', 'staged', 'other'):
            with self.subTest(phase=phase):
                self.target.write_bytes(b'old')
                sibling = self.paths.saves / 'other'
                sibling.write_bytes(b'x')
                def convert(src, stage, **kw):
                    rows = self.staged(src, stage, **kw)
                    large = {'staged': stage / REL, 'native': self.target, 'other': sibling}[phase]
                    with large.open('ab') as f:
                        f.truncate(size)
                    return rows
                def partial():
                    name = 'prior/other' if phase == 'other' else 'next/' + str(REL)
                    return any(0 < p.stat().st_size < size and p.stat().st_size >= 1024 * 1024
                               for p in self.paths.saves.glob('.import-work-*/' + name))
                with patch.object(self.imp, 'convert', side_effect=convert):
                    ok, report = self.imp.run(self.src, overwrite=True, cancelled=partial)
                self.assertFalse(ok, report)
                self.assertIn('Cancelled', report)
                self.assertTrue(self.target.read_bytes().startswith(b'old'))
                self.assertFalse(saves.pending_imports(self.paths.saves))

    def child_import(self, body, prefix=()):
        setup = """
import os, subprocess, sys
from pathlib import Path
from nativ64_launcher import paths, saves, save_fs as tx
from nativ64_launcher.core import Core
from nativ64_launcher.larp_saves import Importer, Row
src, game, repo, rel = map(Path, sys.argv[1:])
p = paths.load(game=str(game)); p.repo = repo
imp = Importer(Core(p))
imp.core.run_up = lambda: False
def convert(src, stage, **kw):
    (stage / rel).parent.mkdir(parents=True)
    (stage / rel).write_bytes(b'new')
    return [Row('ok', rel, 1, '')]
imp.convert = convert
"""
        return subprocess.run([*prefix, sys.executable, '-c', setup + body, self.src,
                               self.paths.game, self.paths.repo, REL], capture_output=True, text=True,
                              env=self.env | {'PYTHONPATH': str(REPO_DIR / 'launcher')})

    def test_exported_titles_survive_import_and_restore_with_mounted_backup_drive(self):
        tools = ['unshare', '--user', '--map-root-user', '--mount', '--propagation', 'private']
        if not shutil.which(tools[0]) or subprocess.run([*tools, 'true'], capture_output=True).returncode:
            self.skipTest('private user/mount namespace unavailable')
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        result = self.child_import("""
export = src.parents[2] / 'export'
export.mkdir(); p.backups.mkdir()
subprocess.run(['mount', '--bind', imp.destination, export], check=True)
subprocess.run(['mount', '-t', 'tmpfs', 'tmpfs', p.backups], check=True)
ok, report = imp.run(src, overwrite=True)
assert ok, report
backup, = saves.list_backups(p.backups)
assert (backup[0] / imp.destination.name / rel).read_bytes() == b'old'
assert (export / rel).read_bytes() == b'old'
assert (imp.destination / rel).read_bytes() == b'new'
assert saves.backup(p.saves, p.backups).is_dir()
second = src.parents[2] / 'second'
second.mkdir()
subprocess.run(['mount', '--bind', imp.destination, second], check=True)
retained = saves.restore(p.saves, p.backups, backup[0], lambda: False).retained
assert (imp.destination / rel).read_bytes() == b'old'
assert (second / rel).read_bytes() == b'new'
assert os.path.samestat(second.stat(), (retained / imp.destination.name).stat())
""", tools)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_interruption_after_exchange_leaves_recoverable_workspace(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        result = self.child_import("""
publish = tx.publish
def interrupted(*args):
    publish(*args)
    if args[1] == 'next':
        os._exit(42)
tx.publish = interrupted
imp.run(src, overwrite=True)
""")
        self.assertEqual(result.returncode, 42, result.stderr)
        work, = saves.pending_imports(self.paths.saves)
        self.assertEqual((work / 'next' / REL).read_bytes(), b'old')
        self.assertEqual(self.target.read_bytes(), b'new')

    def test_bind_alias_of_nested_source_refused_in_private_namespace(self):
        # Mounts disappear with the child namespace. No host capabilities or mounts.
        tools = ['unshare', '--user', '--map-root-user', '--mount', '--propagation', 'private']
        if not shutil.which(tools[0]) or subprocess.run([*tools, 'true'], capture_output=True).returncode:
            self.skipTest('private user/mount namespace unavailable')
        inside = self.imp.destination / 'inside'
        src = fixture(inside / 'larp/data')
        alias = self.root / 'mount'
        alias.mkdir()
        code = """
import os, subprocess, sys
from pathlib import Path
from nativ64_launcher.larp_saves import Importer, Row
from nativ64_launcher import paths
from nativ64_launcher.core import Core
inside, alias, game, repo = map(Path, sys.argv[1:])
subprocess.run(['mount', '--bind', inside, alias], check=True)
p = paths.load(game=str(game)); p.repo = repo
imp = Importer(Core(p))
imp.core.run_up = lambda: False
imp.convert = lambda *a, **k: [Row('slot', Path('user/conf/slot.sav'), 0, '')]
try:
    ok, report = imp.run(alias / 'larp/data')
except ValueError as e:
    ok, report = False, str(e)
assert not ok and 'overlap' in report, report
# Conversely, a bind root in an unrelated part of the selected install tree
# must not receive even a newly created destination directory.
imp.root = alias / 'larp/unused/nativ64'
imp.destination = imp.root / 'game.gamesave'
try:
    imp.run(inside / 'larp')
except ValueError as e:
    assert 'overlap' in str(e), e
else:
    raise AssertionError('accepted destination in selected source')
assert not (inside / 'larp/unused').exists()
"""
        env = self.env | {'PYTHONPATH': str(REPO_DIR / 'launcher')}
        p = subprocess.run([*tools, sys.executable, '-c', code, inside, alias, self.paths.game, self.paths.repo],
                           env=env, capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertTrue(src.is_dir())
        self.assertFalse(self.paths.backups.exists())

    def test_cleanup_error_after_publication_keeps_outcome_and_backup_path(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b'old')
        remove = os.rmdir
        def fail(name, *args, **kw):
            if str(name).startswith('.import-work-'):
                raise OSError('injected cleanup error')
            return remove(name, *args, **kw)
        with patch.object(self.imp, 'convert', side_effect=self.staged), patch.object(os, 'rmdir', fail):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        self.assertIn('imported', report)
        self.assertIn('Workspace retained', report)
        self.assertIn(str(saves.list_backups(self.paths.backups)[0][0]), report)
        self.assertEqual(self.target.read_bytes(), b'new')

    def test_overlap_check_uses_directory_identity(self):
        self.paths.saves.mkdir(parents=True)
        # Feed the identity a bind mount of this directory would expose.
        forbidden = {larp_saves.tx.ident(self.paths.saves.stat())}
        with self.assertRaisesRegex(ValueError, 'overlap'):
            larp_saves.reject_aliases(self.paths.saves, self.src, forbidden)
        with self.assertRaisesRegex(ValueError, 'overlap'):
            with larp_saves.tx.directory(self.paths.saves / 'missing', True, forbidden):
                self.fail('accepted aliased ancestor')
        self.assertFalse((self.paths.saves / 'missing').exists())

    def test_destination_symlink_never_writes_source(self):
        self.paths.saves.mkdir(parents=True)
        self.target.parents[2].symlink_to(self.src)
        with patch.object(self.imp, 'convert', return_value=[Row('Slot', REL, 4, '')]):
            ok, report = self.imp.run(self.src, overwrite=True)
        self.assertFalse(ok)
        self.assertIn('symbolic link', report)
        self.assertFalse((self.src / REL).exists())

    @unittest.skipUnless((REPO_DIR / 'target/larp/release/nativ64-run').is_file(), 'requires the converter')
    def test_source_file_link_into_overwrite_target_is_refused(self):
        self.paths.repo = REPO_DIR
        imp = Importer(self.app)
        self.assertTrue(imp.run(self.src, config='~none')[0])
        original = self.target.read_bytes()
        link = self.src / USER / 'default/Slot/link'
        link.symlink_to(self.target)
        for preview in (True, False):
            ok, report = imp.run(self.src, dry_run=preview, config='~none', overwrite=True)
            self.assertFalse(ok)
            self.assertIn('inside destination title', report)
            self.assertEqual(link.read_bytes(), original)

    @unittest.skipUnless((REPO_DIR / 'target/larp/release/nativ64-run').is_file(), 'requires the converter')
    def test_source_link_through_bind_of_title_parent_is_refused(self):
        tools = ['unshare', '--user', '--map-root-user', '--mount', '--propagation', 'private']
        if not shutil.which(tools[0]) or subprocess.run([*tools, 'true'], capture_output=True).returncode:
            self.skipTest('private user/mount namespace unavailable')
        self.paths.repo = REPO_DIR
        result = self.child_import("""
del imp.convert
assert imp.run(src, config='~none')[0]
alias = src.parents[2] / 'alias'
alias.mkdir()
subprocess.run(['mount', '--bind', p.saves, alias], check=True)
link = src / '0009000000000001/default/Slot/link'
link.symlink_to(alias / imp.destination.name / rel)
original = link.read_bytes()
for preview in (True, False):
    ok, report = imp.run(src, config='~none', dry_run=preview, overwrite=True)
    assert not ok and 'inside destination title' in report, report
    assert link.read_bytes() == original
""", tools)
        self.assertEqual(result.returncode, 0, result.stderr)

    @unittest.skipUnless((REPO_DIR / 'target/larp/release/nativ64-run').is_file(), 'requires the converter')
    def test_quota_failure_precedes_backup_in_preview_and_apply(self):
        self.paths.repo = REPO_DIR
        self.target.parent.mkdir(parents=True)
        size = 256 << 20
        field = lambda b: struct.pack('<I', len(b)) + b
        header = b'n64gsav\x01' + field(b'other') + field(b'') + struct.pack('<I', 1) + field(b'x') + struct.pack('<Q', size)
        with self.target.with_name('other.sav').open('wb') as sparse:
            sparse.write(header)
            sparse.truncate(len(header) + size)
        for extra in (['--dry-run'], []):
            report = io.StringIO()
            self.assertEqual(cli.main(['--import-saves', str(self.src), '--config', '~none', *extra], self.app, report, report), 1)
            self.assertIn('exceeds the 256 MiB quota', report.getvalue())
            self.assertFalse(self.paths.backups.exists())
            self.assertFalse(self.target.exists())

    @unittest.skipUnless((REPO_DIR / 'target/larp/release/nativ64-run').is_file(), 'build the larp runner for CLI round trip')
    def test_real_cli_dry_run_import_skip_overwrite_restore_and_failure(self):
        self.paths.repo = REPO_DIR
        def run(*args, expected=0):
            out = io.StringIO()
            self.assertEqual(cli.main(['--import-saves', *args], core=self.app, out=out, err=out), expected, out.getvalue())
            return out.getvalue()

        with patch.dict(os.environ, self.env | {'LARP_DATA_DIR': str(self.src.parent.parent), 'NATIV64_D3D12': 'not-a-renderer'}, clear=True):
            self.assertIn('1 containers', run())
            before = {p: p.read_bytes() for p in self.src.rglob('*') if p.is_file()}
            # No --config: the source's `default` provider goes to the title's own configuration id.
            own = self.target.parents[1] / larp_saves.Title(ID, 'x').config_id / self.target.name
            self.assertIn(f'{own}: would import', run(str(self.src), '--dry-run'))
            self.assertIn(f'{self.target}: would import', run(str(self.src), '--dry-run', '--config', '~none'))
            self.assertFalse(self.paths.saves.exists())
            self.assertIn('imported', run(str(self.src), '--config', '~none'))
            self.assertEqual({p: p.read_bytes() for p in self.src.rglob('*') if p.is_file()}, before)
            original = self.target.read_bytes()
            (self.src / USER / 'default/Slot/A%2EB').write_text('changed')
            self.assertIn('skipped (exists)', run(str(self.src), '--config', '~none'))
            self.assertEqual(self.target.read_bytes(), original)
            self.assertFalse(self.paths.backups.exists())
            self.assertIn('would overwrite', run(str(self.src), '--dry-run', '--overwrite', '--config', '~none'))
            (self.paths.saves / 'other').write_text('other title data')
            self.assertIn('imported', run(str(self.src), '--overwrite', '--config', '~none'))
            self.assertTrue(self.target.read_bytes().endswith(b'changed'))
            backup, = saves.list_backups(self.paths.backups)
            self.assertEqual((backup[0] / 'other').read_text(), 'other title data')
            self.assertEqual((backup[0] / self.target.relative_to(self.paths.saves)).read_bytes(), original)
            (self.src / USER / 'default/broken~hash').mkdir()
            self.assertIn('failed (no committed version)', run(str(self.src), '--dry-run', expected=1))
