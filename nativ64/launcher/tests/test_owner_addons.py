from helpers import TempHome
from nativ64_launcher.core import Core
from nativ64_launcher.owner_addons import ENV, SWITCH


class LocalAddons(TempHome):
    def setUp(self):
        super().setUp()
        self.binary = self.fake_larp_binary('#!/bin/sh\n[ "$*" = "--check --build-features" ] && echo owner-durables\n')
        self.path = self.paths.config / 'owned-addons.txt'
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.write_text('SKU1,SKU2\n')

    def test_visible_only_with_a_capable_runner_and_the_ids_file(self):
        core = Core(self.paths)
        self.assertEqual(core.table.by_id(SWITCH).page, "advanced")
        self.path.unlink()
        self.hidden()
        self.path.write_text('SKU1,SKU2\n')
        self.binary.write_text('#!/bin/sh\necho owner-durables\nexit 1\n')
        self.hidden()
        self.binary.unlink()
        self.hidden()

    def hidden(self):
        core = Core(self.paths)
        with self.assertRaises(KeyError):
            core.table.by_id(SWITCH)
        c = core.compose()
        self.assertNotIn(ENV, c.environ({ENV: 'inherited'}))
        self.assertFalse(c.errors)
        self.assertFalse(c.warnings)

    def test_owned_is_the_default(self):
        self.assertEqual(Core(self.paths).compose().set[ENV], 'SKU1,SKU2')

    def test_reads_only_local_ids_and_base_unsets(self):
        core = Core(self.paths)
        core.store.set_many({SWITCH: 'owned'}, extra=f'{ENV}=stale')
        self.assertEqual(core.compose().set[ENV], 'SKU1,SKU2')
        self.path.write_text('SKU1\nSKU2')
        self.assertTrue(core.compose().errors)
        self.path.write_text('SKU1, SKU2\n')
        self.assertEqual(core.compose().set[ENV], 'SKU1,SKU2')
        core.store.set(SWITCH, 'base')
        c = core.compose()
        self.assertFalse(c.errors)
        self.assertNotIn(ENV, c.environ({ENV: 'inherited'}))

    def test_file_removed_after_start_falls_back_with_a_warning(self):
        core = Core(self.paths)
        self.path.unlink()
        c = core.compose()
        self.assertIn(str(self.path), ';'.join(c.warnings))
        self.assertNotIn(ENV, c.environ({ENV: 'inherited'}))
