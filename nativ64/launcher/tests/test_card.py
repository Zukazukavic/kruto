"""The Graphics card setting: NVIDIA (the default) leaves every run as it was; AMD gives the
run and the prepare the Radeon's name, Mesa's shader cache, Mesa's radv driver alone and
DRI_PRIME on the card, in place of NVIDIA's variables.

The binaries here are scripts of the tests; no real nativ64-run starts and no card is used.
sysfs, pci.ids and the Vulkan ICD folder are folders of the test's. Every test points the
launcher's checkout at a temporary folder.
"""

import io
import os
import sys
import time
import unittest
from pathlib import Path
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import fake_name, wait_for  # noqa: E402
from test_larp import LarpHome  # noqa: E402
from test_prepare import FAKE_PREPARE  # noqa: E402

from nativ64_launcher import cards, cli, compose, engine  # noqa: E402
from nativ64_launcher import paths as paths_mod  # noqa: E402
from nativ64_launcher import prepare as prep  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.prepare import Preparer  # noqa: E402
from nativ64_launcher.settings import Table, load_table  # noqa: E402

RUN = "/RUN-DIR"
CARD = compose.CARD_ID
ENGINES = {"vulkan": ("vulkan", "victory"), "larp": ("larp", "larp")}
NV_CACHE = ("__GL_SHADER_DISK_CACHE_PATH", "__GL_SHADER_DISK_CACHE_SIZE", "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP")
MESA = ("MESA_SHADER_CACHE_DIR", "MESA_SHADER_CACHE_MAX_SIZE")
DEVICE = ("VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_LOADER_LAYERS_DISABLE", "DRI_PRIME")
LAYERS = "VK_LAYER_NV_*,VK_LAYER_NVIDIA_*"
# A larp stamp's host= line, as the larp prepare writes it from pci.ids.
HOST_NVIDIA = "NVIDIA Corporation GB202 [GeForce RTX 5090] waves=32 views=1000000"
HOST_AMD = "Advanced Micro Devices, Inc. [AMD/ATI] Navi 48 [Radeon RX 9070/9070 XT/9070 GRE] waves=32 views=1000000"
# pci.ids as the test machine's three cards need it: the RX 9070 XT, the integrated Radeon 610M (also
# AMD's) and the RTX 5090.
PCI_IDS = """# a comment
1002  Advanced Micro Devices, Inc. [AMD/ATI]
\t13c0  Granite Ridge [Radeon 610M]
\t\t1043 8877  a subsystem line
\t7550  Navi 48 [Radeon RX 9070/9070 XT/9070 GRE]
\t\t1849 5403  Navi 48 XTX [Steel Legend Radeon RX 9070 XT]
10de  NVIDIA Corporation
\t2b85  GB202 [GeForce RTX 5090]
"""
CARDS_HERE = (("renderD128", "0000:05:00.0", 0x1002, 0x7550), ("renderD129", "0000:01:00.0", 0x10de, 0x2b85),
              ("renderD130", "0000:7f:00.0", 0x1002, 0x13c0))


def table_without_card() -> Table:
    """The table as it was before the Graphics card setting."""
    t = load_table()
    return Table(t.groups, [s for s in t.switches if s.id != CARD])


class CardHome(LarpHome):
    def setUp(self):
        super().setUp()
        self.fake_machine()

    def fake_machine(self, nodes=CARDS_HERE, icds=("radeon_icd.json", "nvidia_icd.json"), where: str = "sys") -> None:
        """sysfs render nodes, pci.ids and the ICD folder of the test's."""
        root = self.root / where
        drm, devices, icd = root / "class" / "drm", root / "devices", root / "icd.d"
        for d in (drm, devices, icd):
            d.mkdir(parents=True, exist_ok=True)
        for node, address, vendor, device in nodes:
            dev = devices / address
            dev.mkdir()
            (dev / "vendor").write_text(f"{vendor:#06x}\n")
            (dev / "device").write_text(f"{device:#06x}\n")
            (drm / node).mkdir()
            (drm / node / "device").symlink_to(dev)
        for name in icds:
            (icd / name).write_text("{}\n")
        (root / "pci.ids").write_text(PCI_IDS)
        self.paths.drm, self.paths.icd_dir, self.paths.pci_ids = drm, icd, root / "pci.ids"

    def config(self, text: str) -> None:
        self.paths.config.mkdir(parents=True, exist_ok=True)
        self.paths.config_file.write_text(text)
        keep = (self.paths.repo, self.paths.drm, self.paths.icd_dir, self.paths.pci_ids)
        self.paths = paths_mod.load(self.env)
        self.paths.repo, self.paths.drm, self.paths.icd_dir, self.paths.pci_ids = keep

    def compose(self, eng: str, card: str, extra: str = "", values: dict | None = None) -> compose.Composed:
        core = Core(self.paths)
        core.store.set_many({engine.VAR: eng, CARD: card, **(values or {})}, extra=extra)
        return core.compose(RUN)

    @property
    def icd(self) -> str:
        return str(self.paths.icd_dir / "radeon_icd.json")


class Setting(CardHome):
    def test_it_is_next_to_the_engine_and_nvidia_is_the_default(self):
        t = load_table()
        self.assertEqual([s.id for s in t.switches[:2]], [engine.VAR, CARD])
        s = t.by_id(CARD)
        self.assertEqual((s.var, s.group, s.label, s.default, s.apply, s.experiment, s.free),
                         (None, "engine", "Graphics card", "nvidia", "card", False, False))
        self.assertEqual([(c.value, c.label) for c in s.choices], [("nvidia", "NVIDIA"), ("amd", "AMD")])
        self.assertFalse(s.in_victory_file)
        self.assertIn("played on 2026-12-01 with the Direct3D 12 engine (since removed) and ray tracing off", s.description)
        self.assertIn("each card needs its own prepare", s.description)
        self.assertNotIn("RTX", s.description + str(s.choices), "the names are config.toml's")
        self.assertNotIn("9070", s.description + str(s.choices))

    def test_it_is_stored_in_the_launchers_settings(self):
        core = Core(self.paths)
        self.assertEqual(core.store.values()[CARD], "nvidia")
        core.store.set(CARD, "amd")
        self.assertIn('"card": "amd"', self.paths.own_settings.read_text())
        self.assertFalse(self.paths.victory_settings.exists())
        self.assertEqual(Core(self.paths).store.values()[CARD], "amd", "read back from the settings file")
        core.store.set(CARD, "nvidia")
        self.assertNotIn(CARD, core.store.own().values, "the default is stored as no entry")

    def test_the_cli_stores_it(self):
        core = Core(self.paths)
        err = io.StringIO()
        self.assertEqual(cli.main(["--card", "amd"], core=core, out=io.StringIO(), err=err), 0)
        self.assertEqual(err.getvalue(), "card: AMD (RX 9070)\n")
        self.assertEqual(Core(self.paths).store.values()[CARD], "amd")
        err = io.StringIO()
        self.assertEqual(cli.main(["--card", "nvidia"], core=core, out=io.StringIO(), err=err), 0)
        self.assertEqual(err.getvalue(), "card: NVIDIA (RTX 5090)\n")
        self.assertNotIn(CARD, core.store.own().values)
        with self.assertRaises(SystemExit), patch("sys.stderr", io.StringIO()):
            cli.parser().parse_args(["--card", "intel"])

    def test_the_cli_with_an_engine_and_print_env(self):
        core = Core(self.paths)
        out, err = io.StringIO(), io.StringIO()
        self.larp_binary()
        self.assertEqual(cli.main(["--engine", "larp", "--card", "amd", "--print-env"], core=core, out=out, err=err), 0)
        self.assertEqual(err.getvalue().splitlines()[1], "card: AMD (RX 9070)")
        lines = out.getvalue().splitlines()
        self.assertIn("NATIV64_GPU=RX 9070", lines)
        self.assertIn("DRI_PRIME=pci-0000_05_00_0!", lines)
        self.assertIn(f"MESA_SHADER_CACHE_DIR={self.paths.state / 'larp-cache' / 'mesa-cache'}", lines)
        self.assertNotIn(f"# {engine.AMD_NEVER.format(name='RX 9070')}", lines, "larp was played on AMD")

    def test_config_toml_names_the_cards(self):
        self.assertEqual(self.paths.cards, {"nvidia": "RTX 5090", "amd": "RX 9070"})
        self.config('card_nvidia = "RTX 4090"\ncard_amd = "9070 XT"\n')
        self.assertEqual(self.paths.cards, {"nvidia": "RTX 4090", "amd": "9070 XT"})
        core = Core(self.paths)
        self.assertEqual(core.compose(RUN).set["NATIV64_GPU"], "RTX 4090")
        core.store.set(CARD, "amd")
        c = core.compose(RUN)
        self.assertEqual((c.set["NATIV64_GPU"], c.set["VICTORY_ADAPTER"]), ("9070 XT", "9070 XT"))
        self.assertEqual(c.set["DRI_PRIME"], "pci-0000_05_00_0!", "the pci.ids name holds it too")
        # "RX 9070 XT" is in the Vulkan name but not in pci.ids ("RX 9070/9070 XT/9070 GRE").
        self.config('card_amd = "RX 9070 XT"\n')
        c = Core(self.paths).compose(RUN)
        self.assertNotIn("DRI_PRIME", c.set)
        self.assertTrue([n for n in c.notes if n.startswith("AMD card: 0 AMD cards named 'RX 9070 XT'")])
        self.config('card_amd = "  "\n')
        self.assertEqual(self.paths.cards, {"nvidia": "RTX 5090", "amd": "RX 9070"}, "a blank name: the default")

    def test_a_value_the_launcher_does_not_know_is_nvidia_with_a_note(self):
        core = Core(self.paths)
        core.store.set(CARD, "intel")
        c = core.compose(RUN)
        self.assertEqual(c.card, "nvidia")
        self.assertEqual(c.set["NATIV64_GPU"], "RTX 5090")
        self.assertIn("Graphics card: 'intel' is not a card the launcher knows; NVIDIA's is used", c.notes)


class NvidiaUnchanged(CardHome):
    """With NVIDIA the environment is byte for byte what it was before the setting."""

    def test_every_engine_composes_what_the_table_before_the_setting_did(self):
        core = Core(self.paths)
        old = table_without_card()
        for eng, _ in ENGINES.values():
            for values, extra in (({}, ""), ({"VICTORY_AMBIENT": "1", "NATIV64_WINDOW": "windowed", "captures": "off",
                                              "NVPRESENT_ENABLE_SMOOTH_MOTION": "1"}, "FOO=1 -u VICTORY_THIN"),
                                  ({}, "NATIV64_RUN=/own -u __GL_SHADER_DISK_CACHE_PATH")):
                core.store.defaults()
                core.store.set_many({engine.VAR: eng, CARD: "nvidia", **values}, extra=extra)
                now = compose.compose(self.paths, core.table, core.store.file_lines(), core.store.values(),
                                      core.store.extra(), RUN)
                before = compose.compose(self.paths, old, core.store.file_lines(),
                                         {k: v for k, v in core.store.values().items() if k != CARD},
                                         core.store.extra(), RUN)
                self.assertEqual("\n".join(now.lines()).encode(), "\n".join(before.lines()).encode(), (eng, extra))
                self.assertEqual((now.source, now.notes, now.dropped), (before.source, before.notes, before.dropped))
                self.assertEqual(engine.warnings(now), engine.warnings(before))
                self.assertEqual(compose.differences(now, compose.defaults(self.paths, core.table, RUN)),
                                 compose.differences(before, compose.defaults(self.paths, old, RUN)))

    def test_the_card_variables_are_the_ones_play_runs_used(self):
        c = Core(self.paths).compose(RUN)
        self.assertEqual(c.card, "nvidia")
        self.assertEqual((c.set["NATIV64_GPU"], c.source["NATIV64_GPU"]), ("RTX 5090", "fixed"))
        self.assertEqual([(k, c.set[k], c.source[k]) for k in NV_CACHE], [
            ("__GL_SHADER_DISK_CACHE_PATH", str(self.paths.state / "larp-cache" / "nvidia-glcache"), "engine"),
            ("__GL_SHADER_DISK_CACHE_SIZE", "17179869184", "fixed"),
            ("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1", "fixed")])
        for k in ("VICTORY_ADAPTER", *MESA, *DEVICE):
            self.assertNotIn(k, c.set)
        self.assertEqual([w for w in engine.warnings(c) if "AMD" in w], [])
        self.assertEqual(Core(self.paths).differences(c), [])

    def test_smooth_motion_stays_with_nvidia(self):
        c = self.compose("larp", "nvidia", values={"NVPRESENT_ENABLE_SMOOTH_MOTION": "1"})
        self.assertEqual(c.set["NVPRESENT_ENABLE_SMOOTH_MOTION"], "1")


class Amd(CardHome):
    def test_each_engine_differs_from_nvidia_in_these_variables_only(self):
        for name, (eng, base) in ENGINES.items():
            nv, amd = self.compose(eng, "nvidia"), self.compose(eng, "amd")
            changed = {k: v for k, v in amd.set.items() if nv.set.get(k) != v}
            self.assertEqual(changed, {
                "NATIV64_GPU": "RX 9070",
                "VICTORY_ADAPTER": "RX 9070",
                "MESA_SHADER_CACHE_DIR": str(self.paths.state / f"{base}-cache" / "mesa-cache"),
                "MESA_SHADER_CACHE_MAX_SIZE": "16G",
                "VK_DRIVER_FILES": self.icd,
                "VK_ICD_FILENAMES": self.icd,
                "VK_LOADER_LAYERS_DISABLE": LAYERS,
                "DRI_PRIME": "pci-0000_05_00_0!",
            }, name)
            self.assertEqual([k for k in nv.set if k not in amd.set], list(NV_CACHE), name)
            self.assertEqual(amd.unset, nv.unset, name)
            # The card's variables take NVIDIA's places: run.env keeps its order.
            keys = list(nv.set)
            gpu, cache = keys.index("NATIV64_GPU"), keys.index(NV_CACHE[0])
            self.assertEqual(list(amd.set), keys[:gpu + 1] + ["VICTORY_ADAPTER"] + keys[gpu + 1:cache]
                             + list(MESA) + list(DEVICE) + keys[cache + 3:], name)
            self.assertEqual(amd.card, "amd")
            self.assertEqual([n for n in amd.notes if n.startswith("AMD card: ") and "unset" in n], [], name)

    def test_the_differences_name_the_card(self):
        core = Core(self.paths)
        core.store.set(CARD, "amd")
        larp = self.paths.state / "larp-cache"  # the default engine's
        self.assertEqual(core.differences(), [
            "NATIV64_GPU=RX 9070    [card]",
            "VICTORY_ADAPTER=RX 9070    [card]",
            f"MESA_SHADER_CACHE_DIR={larp / 'mesa-cache'}    [engine]",  # (the larp base names its folder)
            "MESA_SHADER_CACHE_MAX_SIZE=16G    [card]",
            f"VK_DRIVER_FILES={self.icd}    [card]",
            f"VK_ICD_FILENAMES={self.icd}    [card]",
            f"VK_LOADER_LAYERS_DISABLE={LAYERS}    [card]",
            "DRI_PRIME=pci-0000_05_00_0!    [card]",
            f"__GL_SHADER_DISK_CACHE_PATH not set (default __GL_SHADER_DISK_CACHE_PATH={larp / 'nvidia-glcache'})",
            "__GL_SHADER_DISK_CACHE_SIZE not set (default __GL_SHADER_DISK_CACHE_SIZE=17179869184)",
            "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP not set (default __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1)",
        ])

    def test_nvidias_variables_from_the_settings_are_unset(self):
        c = self.compose("larp", "amd", values={"NVPRESENT_ENABLE_SMOOTH_MOTION": "1"})
        self.assertNotIn("NVPRESENT_ENABLE_SMOOTH_MOTION", c.set)
        self.assertIn("NVPRESENT_ENABLE_SMOOTH_MOTION", c.unset)
        self.assertEqual(c.source["NVPRESENT_ENABLE_SMOOTH_MOTION"], "card")
        self.assertIn("AMD card: NVPRESENT_ENABLE_SMOOTH_MOTION=1 is for NVIDIA's driver; unset with this card", c.notes)
        self.assertIn("-u NVPRESENT_ENABLE_SMOOTH_MOTION", c.lines())
        c = self.compose("larp", "amd", "NVPRESENT_ENABLE_SMOOTH_MOTION=1 __GL_SYNC_TO_VBLANK=0")
        self.assertEqual((c.set["NVPRESENT_ENABLE_SMOOTH_MOTION"], c.set["__GL_SYNC_TO_VBLANK"]), ("1", "0"),
                         "the extra line still wins")
        self.assertNotIn("NVPRESENT_ENABLE_SMOOTH_MOTION", c.unset)

    def test_the_extra_line_still_wins(self):
        c = self.compose("larp", "amd", "NATIV64_GPU=9070XT MESA_SHADER_CACHE_MAX_SIZE=4G DRI_PRIME=1 -u VK_DRIVER_FILES")
        self.assertEqual((c.set["NATIV64_GPU"], c.source["NATIV64_GPU"]), ("9070XT", "extra"))
        self.assertEqual((c.set["MESA_SHADER_CACHE_MAX_SIZE"], c.set["DRI_PRIME"]), ("4G", "1"))
        self.assertIn("VK_DRIVER_FILES", c.unset)
        self.assertIn("NATIV64_GPU=9070XT from the extra line picks the card; the driver's cache variables "
                      "still follow the Graphics card setting (amd)", c.notes)
        c = self.compose("larp", "amd", "MESA_SHADER_CACHE_DIR=/own/mesa")
        self.assertEqual((c.set["MESA_SHADER_CACHE_DIR"], c.source["MESA_SHADER_CACHE_DIR"]), ("/own/mesa", "extra"))
        c = self.compose("larp", "nvidia", "'NATIV64_GPU=RX 9070'")
        self.assertEqual(c.set["NATIV64_GPU"], "RX 9070")
        self.assertIn("__GL_SHADER_DISK_CACHE_PATH", c.set)
        self.assertNotIn("DRI_PRIME", c.set, "the setting's card picks the device variables")
        self.assertTrue([n for n in c.notes if n.startswith("NATIV64_GPU=RX 9070 from the extra line")])
        c = self.compose("larp", "amd", "'NATIV64_GPU=RX 9070'")
        self.assertFalse([n for n in c.notes if "NATIV64_GPU" in n], "the setting's own name: nothing to say")

    def test_one_warning_line_with_the_vulkan_engine_only(self):
        never = ("AMD card (RX 9070): never played with this engine; on this card only larp has been "
                 "played (2026-12-06).")
        w = engine.warnings(self.compose(ENGINES["vulkan"][0], "amd"))
        self.assertEqual(w[-1], never)
        self.assertEqual(len([line for line in w if "AMD" in line]), 1)
        self.assertFalse([w for w in engine.warnings(self.compose(ENGINES["larp"][0], "amd")) if "AMD" in w],
                         "larp was played on the AMD card")
        for eng, _ in ENGINES.values():
            self.assertFalse([w for w in engine.warnings(self.compose(eng, "nvidia")) if "AMD" in w], eng)

    def test_a_default_engine_run_on_the_amd_card_has_no_card_warning(self):
        core = Core(self.paths)
        self.larp_binary()
        core.store.set(CARD, "amd")
        self.assertEqual([h for h in core.run_compose()(RUN).header if "AMD" in h], [])
        core.store.set(CARD, "nvidia")
        self.assertEqual([h for h in core.run_compose()(RUN).header if "AMD" in h], [])


class FindingTheCard(CardHome):
    def test_the_integrated_radeon_is_not_the_card(self):
        self.assertEqual(cards.amd_cards(self.paths.drm, self.paths.pci_ids, "RX 9070"), ["0000:05:00.0"])
        self.assertEqual(cards.amd_cards(self.paths.drm, self.paths.pci_ids, "Radeon"),
                         ["0000:05:00.0", "0000:7f:00.0"], "two AMD cards; the name tells them apart")
        self.assertEqual(cards.amd_cards(self.paths.drm, self.paths.pci_ids, "RTX 5090"), [], "AMD's only")

    def test_not_exactly_one_card_no_dri_prime_and_a_note(self):
        self.fake_machine(nodes=CARDS_HERE[1:], where="sys-none")
        c = self.compose("larp", "amd")
        self.assertNotIn("DRI_PRIME", c.set)
        self.assertIn("AMD card: 0 AMD cards named 'RX 9070' found, not one; DRI_PRIME not set "
                      "(card_amd_pci in config.toml names the card)", c.notes)
        self.assertEqual(c.set["VK_DRIVER_FILES"], str(self.paths.icd_dir / "radeon_icd.json"), "the rest is set")
        two = (*CARDS_HERE, ("renderD131", "0000:08:00.0", 0x1002, 0x7550))
        self.fake_machine(nodes=two, where="sys-two")
        c = self.compose("larp", "amd")
        self.assertNotIn("DRI_PRIME", c.set)
        self.assertTrue([n for n in c.notes if n.startswith("AMD card: 2 AMD cards named 'RX 9070' found")])

    def test_config_toml_may_name_the_cards_address(self):
        self.config('card_amd_pci = "0000:0a:00.0"\n')
        self.assertEqual(self.compose("larp", "amd").set["DRI_PRIME"], "pci-0000_0a_00_0!")
        self.config('card_amd_pci = "pci-0000_0b_00_0!"\n')
        self.assertEqual(self.compose("larp", "amd").set["DRI_PRIME"], "pci-0000_0b_00_0!")

    def test_no_radv_manifest_no_driver_variables_and_a_note(self):
        self.fake_machine(icds=("nvidia_icd.json", "lvp_icd.json"), where="sys-noicd")
        c = self.compose("larp", "amd")
        for k in ("VK_DRIVER_FILES", "VK_ICD_FILENAMES"):
            self.assertNotIn(k, c.set)
        self.assertIn(f"AMD card: no Mesa radv manifest (radeon_icd*.json) in {self.paths.icd_dir}; "
                      "VK_DRIVER_FILES and VK_ICD_FILENAMES not set", c.notes)
        self.assertEqual(c.set["VK_LOADER_LAYERS_DISABLE"], LAYERS)

    def test_the_64_bit_manifest_comes_first(self):
        self.fake_machine(icds=("radeon_icd.i686.json", "radeon_icd.x86_64.json"), where="sys-multi")
        self.assertEqual(cards.radeon_icd(self.paths.icd_dir), self.paths.icd_dir / "radeon_icd.x86_64.json")
        self.fake_machine(icds=("radeon_icd.i686.json",), where="sys-32")
        self.assertEqual(cards.radeon_icd(self.paths.icd_dir), self.paths.icd_dir / "radeon_icd.i686.json")
        self.assertIsNone(cards.radeon_icd(self.root / "nowhere"))

    def test_pci_names_as_the_larp_prepare_makes_them(self):
        self.assertEqual(cards.pci_name(PCI_IDS, 0x1002, 0x7550),
                         "Advanced Micro Devices, Inc. [AMD/ATI] Navi 48 [Radeon RX 9070/9070 XT/9070 GRE]")
        self.assertEqual(cards.pci_name(PCI_IDS, 0x1002, 0x1234), "Advanced Micro Devices, Inc. [AMD/ATI]")
        self.assertEqual(cards.pci_name(PCI_IDS, 0x8086, 0x1234), "")
        self.assertEqual(cards.dri_prime("0000:05:00.0"), "pci-0000_05_00_0!")


class Vkd3dChoices(CardHome):
    """The two vkd3d-proton choices the AMD card's runs used: prefix-bigheap and no descriptor heap."""

    def test_the_build_and_the_flag_are_choices_and_the_defaults_stay(self):
        t = load_table()
        prefix, config = t.by_id("VKD3D_PREFIX"), t.by_id("VKD3D_CONFIG")
        self.assertEqual([c.value for c in prefix.choices], ["prefix-diag2", "prefix-diag2s", "prefix-bigheap", "prefix-v32-diag2", "prefix-v32-bigheap"])
        self.assertEqual([c.value for c in config.choices], ["fault", "fault,breadcrumbs", "fault,no_descriptor_heap", ""])
        self.assertEqual((prefix.default, config.default), ("prefix-diag2", "fault"))
        self.assertIn("1,000,000", prefix.description)
        self.assertIn("mouths", config.description)
        self.assertIn("kHqDK7", config.description)

    def test_they_reach_the_run(self):
        c = self.compose("larp", "amd", values={"VKD3D_PREFIX": "prefix-bigheap", "VKD3D_CONFIG": "fault,no_descriptor_heap"})
        lib = self.paths.vkd3d / "prefix-bigheap" / "lib"
        self.assertEqual(c.set["LD_PRELOAD"], f"{lib}/libvkd3d-proton-d3d12core.so {lib}/libvkd3d-proton-d3d12.so")
        self.assertEqual((c.set["VKD3D_CONFIG"], c.source["VKD3D_CONFIG"]), ("fault,no_descriptor_heap", "launcher"))
        Core(self.paths).store.defaults()
        c = self.compose("larp", "nvidia")
        self.assertEqual(c.set["VKD3D_CONFIG"], "fault")
        self.assertIn("/prefix-diag2/lib/", c.set["LD_PRELOAD"])


class DriverCache(CardHome):
    def test_each_card_gets_its_drivers_cache(self):
        state = self.paths.state
        self.assertEqual(compose.driver_cache(state), [
            ("__GL_SHADER_DISK_CACHE_PATH", str(state / "victory-cache" / "nvidia-glcache")),
            ("__GL_SHADER_DISK_CACHE_SIZE", str(16 * 1024 ** 3)),
            ("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1")])
        self.assertEqual(compose.driver_cache(state, "larp", "amd"), [
            ("MESA_SHADER_CACHE_DIR", str(state / "larp-cache" / "mesa-cache")),
            ("MESA_SHADER_CACHE_MAX_SIZE", "16G")])

    def test_the_mesa_folder_is_made_as_nvidias_is(self):
        c = self.compose("larp", "amd")
        folder = self.paths.state / "larp-cache" / "mesa-cache"
        self.assertFalse(folder.exists())
        compose.make_driver_cache(c.environ({}))
        self.assertTrue(folder.is_dir())
        self.assertFalse((self.paths.state / "larp-cache" / "nvidia-glcache").exists())


class Prepare(CardHome):
    def started_env(self, core: Core) -> dict:
        with patch("nativ64_launcher.prepare.subprocess.Popen") as popen:
            popen.return_value.pid = 1 << 30  # no such process
            core.prepare("used")
        return popen.call_args[1]["env"]

    def test_the_prepare_gets_the_runs_card(self):
        for eng, base in (("larp", "larp"),):
            core = self.larp_core()
            self.larp_binary()
            self.binary(self.paths.host_binary, "#!/bin/sh\nexit 0\n")
            core.store.set_many({engine.VAR: eng, CARD: "amd", "NVPRESENT_ENABLE_SMOOTH_MOTION": "1"})
            env = self.started_env(core)
            run = core.run_compose()(RUN).environ(os.environ)
            for k in ("NATIV64_GPU", "VICTORY_ADAPTER", "NATIV64_D3D12", *MESA, *DEVICE):
                self.assertEqual(env.get(k), run.get(k), (eng, k))
            self.assertEqual((env["NATIV64_GPU"], env["DRI_PRIME"]), ("RX 9070", "pci-0000_05_00_0!"))
            self.assertNotIn("NVPRESENT_ENABLE_SMOOTH_MOTION", env)
            self.assertEqual([k for k in NV_CACHE if k in env and k not in os.environ], [])
            self.assertTrue((self.paths.state / f"{base}-cache" / "mesa-cache").is_dir(), base)
            self.assertEqual((core.preparer.current().card, core.preparer.current().base), ("RX 9070", base))
            os.unlink(core.preparer.current_file)

    def test_a_card_left_out_of_the_extra_line_is_run_native_shs_default(self):
        core = self.larp_core()
        self.larp_binary()
        core.store.set_many({CARD: "amd"}, extra="-u NATIV64_GPU")
        self.assertEqual(self.started_env(core)["NATIV64_GPU"], "RTX 5090", "as run-native.sh gives the run")
        self.assertEqual(core.card(), "RTX 5090")

    def stamp(self, base: str, binary, host: str | None) -> None:
        st = binary.stat()
        folder = self.paths.state / f"{base}-cache"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "prepare-stamp.txt").write_text(
            f"binary={binary}\nbinary_size={st.st_size}\nbinary_mtime={int(st.st_mtime)}\nkey=00\n"
            + (f"host={host}\n" if host is not None else "") + f"finished={int(time.time())}\n")

    def record(self, base: str, card: str) -> None:
        (self.paths.state / f"{base}-cache" / "prepare-card.txt").write_text(card + "\n")

    def test_a_larp_stamp_of_the_other_card_shows_the_hint(self):
        core = self.larp_core()
        b = self.larp_binary()
        self.stamp("larp", b, HOST_NVIDIA)
        self.assertFalse(core.preparer.unprepared())
        self.assertFalse(core.preparer.other_card())
        core.store.set(CARD, "amd")
        self.assertTrue(core.preparer.unprepared())
        self.assertTrue(core.preparer.other_card())
        self.stamp("larp", b, HOST_AMD)
        self.assertTrue(core.preparer.unprepared(), "no record: the last prepare was NVIDIA's")
        self.record("larp", "RX 9070")
        self.assertFalse(core.preparer.unprepared())
        core.store.set(CARD, "nvidia")
        self.assertTrue(core.preparer.unprepared())
        core.store.set_many({}, extra="'NATIV64_GPU=RX 9070'")
        self.assertFalse(core.preparer.unprepared(), "the extra line's card is the run's")
        self.stamp("larp", b, "card unknown waves=32 views=1000000")
        self.assertTrue(core.preparer.unprepared(), "a prepare that found no card is not this card's")

    def test_a_stamp_without_a_card_follows_the_launchers_record(self):
        core = Core(self.paths)
        b = self.larp_binary()
        self.stamp("larp", b, None)
        self.assertFalse(core.preparer.unprepared(), "no record: NVIDIA's, as every prepare before the setting")
        core.store.set(CARD, "amd")
        self.assertTrue(core.preparer.unprepared())
        self.assertTrue(core.preparer.other_card())
        self.record("larp", "RX 9070")
        self.assertFalse(core.preparer.unprepared())
        core.store.set(CARD, "nvidia")
        self.assertTrue(core.preparer.unprepared())
        self.assertTrue(core.preparer.other_card())
        (self.paths.state / "larp-cache" / "prepare-stamp.txt").unlink()
        self.assertTrue(core.preparer.unprepared())
        self.assertFalse(core.preparer.other_card(), "no stamp: not prepared, for no card")

    def test_the_stamp_check(self):
        self.assertTrue(prep.other_card({"host": HOST_NVIDIA}, "RX 9070"))
        self.assertFalse(prep.other_card({"host": HOST_AMD}, "RX 9070"))
        self.assertFalse(prep.other_card({"binary": "/x"}, "RX 9070"))
        self.assertFalse(prep.other_card({"host": HOST_NVIDIA}, None))

    def run_fake_prepare(self, mode: str = "done") -> Core:
        """A prepare of the default engine through the CLI with the fake program, card AMD."""
        self.fake_game()
        pname = "fkp-" + fake_name()[6:]
        script = self.root / pname
        script.write_text(FAKE_PREPARE.format(python=sys.executable), encoding="utf-8")
        script.chmod(0o755)
        preparer = Preparer(self.paths, process_name=pname)
        core = self.larp_core(preparer=preparer)
        core.store.set_many({engine.VAR: "larp", CARD: "amd"})  # (first: the stamp's folder follows the engine)
        core.store.set_many({}, extra=f"NATIV64_RUN={script} FAKE_STAMP={preparer.stamp} FAKE_BINARY={script} "
                                  f"FAKE_PREPARE={mode}")
        try:
            out = io.StringIO()
            cli.main(["--prepare"], core=core, out=out, err=io.StringIO())
        finally:
            preparer.stop(kill=True)
            wait_for(lambda: not preparer.running())
            for p in preparer._children:
                p.wait()
        return core

    def test_a_prepare_that_ends_well_records_its_card(self):
        self.run_fake_prepare()
        record = self.paths.state / "larp-cache" / "prepare-card.txt"
        self.assertEqual(record.read_text(), "RX 9070\n")
        self.assertFalse((self.paths.state / "victory-cache").exists())

    def test_a_failed_prepare_records_nothing(self):
        core = self.run_fake_prepare("fail")
        self.assertFalse((self.paths.state / "larp-cache" / "prepare-card.txt").exists())
        core.preparer.settle()
        self.assertFalse((self.paths.state / "larp-cache" / "prepare-card.txt").exists())


class Window(CardHome):
    def setUp(self):
        super().setUp()
        from PySide6 import QtCore, QtWidgets

        from nativ64_launcher import gui
        self.app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
        self.tip = QtCore.Qt.ItemDataRole.ToolTipRole
        self.c, _ = self.core()
        self.w = gui.MainWindow(self.c)

    def tearDown(self):
        self.w.timer.stop()
        self.w.close()
        self.w.deleteLater()
        self.app.processEvents()
        super().tearDown()

    def test_picking_amd(self):
        combo = self.w.settings.combos[CARD]
        self.assertEqual([combo.itemText(i) for i in range(combo.count())], ["NVIDIA (default)", "AMD"])
        self.assertEqual(combo.itemData(1, self.tip), "NATIV64_GPU=RX 9070")
        self.assertNotIn("AMD", self.w.run_page.hint.text())
        combo.setCurrentIndex(1)
        self.assertEqual(self.c.store.values()[CARD], "amd")
        diff = self.w.settings.diff.toPlainText()
        self.assertIn("NATIV64_GPU=RX 9070    [card]", diff)
        self.assertIn("DRI_PRIME=pci-0000_05_00_0!    [card]", diff)
        self.assertNotIn(engine.AMD_NEVER.format(name='RX 9070'), diff, "larp, the default, was played on AMD")
        self.w.tick()
        self.assertNotIn(engine.AMD_NEVER.format(name="RX 9070"), self.w.run_page.hint.text())

    def test_the_description_shows_the_names(self):
        from PySide6 import QtWidgets
        texts = [w.text() for w in self.w.settings.findChildren(QtWidgets.QLabel)]
        self.assertTrue([t for t in texts if "NVIDIA is the card whose name holds “RTX 5090”" in t
                         and "AMD is the card whose name holds “RX 9070”" in t])

    def test_a_prepare_of_the_other_card_is_named(self):
        b = self.larp_binary()
        Prepare.stamp(self, "larp", b, HOST_NVIDIA)
        self.c.store.set(engine.VAR, "larp")
        self.w.settings.refresh()
        self.w.tick()
        self.assertNotIn(prep.HINT_CARD, self.w.run_page.hint.text())
        self.w.settings.combos[CARD].setCurrentIndex(1)
        self.w.tick()
        self.assertEqual(self.w.run_page.hint.text().splitlines()[-1], prep.HINT_CARD)
        self.assertIn("(for another card than the chosen one)", self.w.prepare_page.last.text())


if __name__ == "__main__":
    unittest.main()
