"""The engine switch: larp, or vkx (experimental) where the runner has it and an NVIDIA card is in.
Each engine shows its own settings and has its own profile list; the values of the other's stay.
The runners here are scripts of the tests that answer `--check --engines`; nothing starts a
title. sysfs, pci.ids and the config folder are the test's own (a temporary home)."""
import threading
import json
import os
import unittest
from pathlib import Path

os.environ["QT_QPA_PLATFORM"] = "offscreen"

from helpers import close_window  # noqa: E402
from PySide6 import QtWidgets  # noqa: E402
from test_card import CARDS_HERE, PCI_IDS, CardHome  # noqa: E402

from nativ64_launcher import compose  # noqa: E402
from nativ64_launcher import core as core_mod  # noqa: E402
from nativ64_launcher.core import Core  # noqa: E402
from nativ64_launcher.settings import ENGINE_LAYOUT, Presets, load_profiles, load_table  # noqa: E402

APP = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
RUN = "/RUN-DIR"
NVIDIA_ONLY = tuple(c for c in CARDS_HERE if c[2] == 0x10de)
AMD_ONLY = tuple(c for c in CARDS_HERE if c[2] == 0x1002)
VKX_RUNNER = '#!/bin/sh\n[ "$*" = "--check --engines" ] && echo "engines: larp vkx"\nexit 0\n'
LARP_RUNNER = '#!/bin/sh\n[ "$*" = "--check --engines" ] && echo "engines: larp"\nexit 0\n'
OLD_RUNNER = '#!/bin/sh\necho "nativ64-run: unknown option $1" >&2\nexit 2\n'
TABLE = load_table()
LARP_ONLY = {s.id for s in TABLE.switches if s.engines == ("larp",)}
VKX_ONLY = {s.id for s in TABLE.switches if s.engines == ("vkx",)}
SHARED = {s.id for s in TABLE.switches} - LARP_ONLY - VKX_ONLY


class EngineHome(CardHome):
    def machine(self, nodes, runner=VKX_RUNNER, where=None, engine="larp") -> Core:
        self.machines = getattr(self, "machines", 0) + 1
        self.fake_machine(nodes=nodes, where=where or f"machine{self.machines}")
        c, _ = self.core(engine=engine)
        self.fake_larp_binary(runner)
        return c


class Availability(EngineHome):
    """vkx is offered only with a vkx runner and an NVIDIA card (the launcher's card detection)."""

    def test_by_the_cards_in_the_computer(self):
        for name, nodes, expect in (("NVIDIA only", NVIDIA_ONLY, True), ("AMD only", AMD_ONLY, False),
                                    ("both", CARDS_HERE, True), ("none", (), False)):
            with self.subTest(machine=name):
                c = self.machine(nodes, where=f"sys-{name.replace(' ', '-')}")
                ok, why = c.engine_available("vkx")
                self.assertEqual(ok, expect)
                self.assertEqual(why, "" if expect else core_mod.NEEDS_NVIDIA)
                self.assertEqual(c.engine_available("larp"), (True, ""))

    def test_a_card_named_in_config_toml_counts(self):
        c = self.machine(())
        self.config('card_nvidia = "RTX 5090"\n')
        c = Core(self.paths, runner=c.runner, preparer=c.preparer)
        self.assertEqual(c.engine_available("vkx"), (True, ""))

    def test_the_runner_is_asked(self):
        for runner, why in ((LARP_RUNNER, core_mod.NO_VKX_RUNNER), (OLD_RUNNER, core_mod.NO_VKX_RUNNER)):
            with self.subTest(runner=runner.splitlines()[1]):
                c = self.machine(NVIDIA_ONLY, runner, where=f"sys-{len(why)}-{len(runner)}")
                self.assertEqual(c.engine_available("vkx"), (False, why))
        c = self.machine(NVIDIA_ONLY, where="sys-missing")
        self.paths.larp_binary.unlink()
        ok, why = c.engine_available("vkx")
        self.assertFalse(ok)
        self.assertIn("not built", why)

    def test_the_query_once_per_launcher(self):
        c = self.machine(NVIDIA_ONLY)
        self.assertTrue(c.engine_available("vkx")[0])
        self.paths.larp_binary.write_text(LARP_RUNNER)  # not asked again
        self.assertTrue(c.engine_available("vkx")[0])


NR_FOUND = ('#!/bin/sh\n[ "$*" = "--check --engines" ] && printf "engines: larp vkx\\n'
            'vkx dlss-nr: /pkg/lib/dlss-nr/nvngx_dlssnr.dll\\n"\nexit 0\n')
NR_NONE = ('#!/bin/sh\n[ "$*" = "--check --engines" ] && printf "engines: larp vkx\\n'
           'vkx dlss-nr: none (/pkg/lib/dlss-nr/nvngx_dlssnr.dll, /home/somebody/.local/share/nativ64/dlss-nr/nvngx_dlssnr.dll)\\n"'
           '\nexit 0\n')


class DlssNr(EngineHome):
    """DLSS 5's file: the launcher shows the one the runner finds (its own search, one place)."""

    def test_the_runners_answer(self):
        self.assertEqual(core_mod.dlssnr_of((0, "engines: larp vkx\nvkx dlss-nr: /a/nvngx_dlssnr.dll\n", "")),
                         ("/a/nvngx_dlssnr.dll", ""))
        self.assertEqual(core_mod.dlssnr_of((0, "engines: larp vkx\nvkx dlss-nr: none (/a, /b)\n", "")),
                         (None, "/a, /b"))
        self.assertEqual(core_mod.dlssnr_of((0, "engines: larp vkx\n", "")), (None, ""), "an older runner")
        self.assertEqual(core_mod.dlssnr_label(("/a/x.dll", "")), "Found: /a/x.dll")
        env = {"HOME": "/home/somebody"}
        self.assertEqual(core_mod.dlssnr_label(("/home/somebody/.local/share/nativ64/dlss-nr/nvngx_dlssnr.dll", ""), env),
                         "Found: dlss-nr/nvngx_dlssnr.dll", "inside nativ64's folder: the part after it")
        self.assertEqual(core_mod.dlssnr_label(("/home/somebody/games/nvngx_dlssnr.dll", ""), env),
                         "Found: ~/games/nvngx_dlssnr.dll", "elsewhere: no user name")
        self.assertEqual(core_mod.dlssnr_label(("/data/nvngx_dlssnr.dll", ""), {**env, "XDG_DATA_HOME": "/data"}),
                         "Found: /data/nvngx_dlssnr.dll")
        self.assertEqual(core_mod.dlssnr_label(("/data/nativ64/x.dll", ""), {**env, "XDG_DATA_HOME": "/data"}),
                         "Found: x.dll")
        self.assertEqual(core_mod.dlssnr_label((None, "/a, /b")), "Not set: no nvngx_dlssnr.dll found")
        self.assertEqual(core_mod.dlssnr_label((None, "")), "Not set")

    def test_found_needs_no_note(self):
        c = self.machine(NVIDIA_ONLY, NR_FOUND)
        self.assertEqual(c.runner_engines(), ({"larp", "vkx"}, ""))
        self.assertEqual(c.vkx_dlssnr(), ("/pkg/lib/dlss-nr/nvngx_dlssnr.dll", ""))
        self.assertEqual(c.vkx_dlssnr_note({"NATIV64_VKX_DLSS_NR": "on", core_mod.DLSSNR_VAR: ""}), "")

    def test_none_found_says_where_it_looked_when_neural_rendering_is_on(self):
        c = self.machine(NVIDIA_ONLY, NR_NONE)
        self.assertEqual(c.vkx_dlssnr_note({"NATIV64_VKX_DLSS_NR": "off", core_mod.DLSSNR_VAR: ""}), "")
        self.assertEqual(c.vkx_dlssnr_note({"NATIV64_VKX_DLSS_NR": "on", core_mod.DLSSNR_VAR: "/my.dll"}), "")
        note = c.vkx_dlssnr_note({"NATIV64_VKX_DLSS_NR": "on", core_mod.DLSSNR_VAR: ""})
        from nativ64_launcher.paths import mask_user
        self.assertIn(mask_user("/home/somebody/.local/share/nativ64/dlss-nr/nvngx_dlssnr.dll"), note, "as shown: no user name")


class RunnerReadsTheSwitches(unittest.TestCase):
    """Every variable the launcher shows under vkx is one the runner's vkx settings read."""

    def test_each_vkx_variable_is_read(self):
        root = Path(__file__).resolve().parents[2]
        src = "".join((root / "crates/nativ64-vkx/src" / f).read_text() for f in ("settings.rs", "device.rs"))
        runner = (root / "crates/nativ64-loader/src/bin/nativ64-run.rs").read_text()
        # Read elsewhere: nativ64's own (input, sound, threads, windows) or a variable the
        # environment hands to the driver.
        # LARP_PROMPTS: larp's button-prompt hook, placed under vkx too (nativ64-larp).
        elsewhere = {"NVPRESENT_ENABLE_SMOOTH_MOTION", "LARP_DSP_GAIN", "LARP_DSP_CONVOLVE", "LARP_PROMPTS"}
        for s in TABLE.for_engine("vkx"):
            if not s.var or s.var in elsewhere or not s.var.startswith(("NATIV64_VKX_", "LARP_")):
                continue
            with self.subTest(var=s.var):
                self.assertTrue(f'"{s.var}"' in src or f'"{s.var}"' in runner, f"{s.var} is shown under vkx but not read")


class Fallback(EngineHome):
    def test_vkx_saved_but_unavailable_runs_larp_for_the_session(self):
        c = self.machine(AMD_ONLY)
        c.store.set_engine("vkx")  # saved when the computer had an NVIDIA card
        self.assertEqual(c.engine, "larp")
        note = c.engine_note()
        self.assertEqual(note, "vkx (experimental) is chosen but needs an NVIDIA graphics card: this session "
                               "uses larp. The choice stays saved.")
        composed = c.compose(RUN)
        self.assertIn(note, composed.notes)
        self.assertEqual(composed.set["NATIV64_D3D12"], "larp")
        self.assertEqual(json.loads(self.paths.own_settings.read_text())["engine"], "vkx", "kept")
        with self.assertRaises(ValueError):
            c.set_engine("vkx")

    def test_vkx_is_the_default_on_a_detected_geforce_rtx_50(self):
        c = self.machine(CARDS_HERE, engine=None)
        self.assertFalse(c.store.engine_chosen)
        self.assertEqual((c.engine, c.engine_note()), ("vkx", ""))
        self.assertEqual(c.compose(RUN).set["NATIV64_D3D12"], "vkx")

    def test_all_detected_nvidia_models_default_to_vkx_even_without_pci_names(self):
        for i, name in enumerate(("GeForce RTX 5070 Ti", "GeForce RTX 4060 Laptop GPU", "GeForce RTX 3080 Ti",
                                  "RTX 5000 Ada Generation", "GeForce GTX 1080", "")):
            with self.subTest(name=name):
                ids = PCI_IDS.replace("GeForce RTX 5090", name) if name else ""
                self.fake_machine(NVIDIA_ONLY, where=f"model{i}", ids=ids)
                c, _ = self.core(engine=None)
                self.fake_larp_binary(VKX_RUNNER)
                self.assertEqual((c.engine, c.engine_note()), ("vkx", ""))
                self.assertEqual(c.compose(RUN).set["NATIV64_D3D12"], "vkx")
                self.assertFalse(c.store.engine_chosen)

    def test_driver_model_fills_in_a_missing_pci_name_by_address(self):
        from nativ64_launcher.cards import detect_cards
        self.fake_machine(NVIDIA_ONLY, where="no-ids", ids="")
        gpus = self.root / "gpus"
        gpu = gpus / NVIDIA_ONLY[0][1]
        gpu.mkdir(parents=True)
        (gpu / "information").write_text("Model:\t NVIDIA GeForce RTX 5080 Laptop GPU\n")
        cards = detect_cards(self.drm, self.ids, nvidia_gpus=gpus)
        self.assertEqual(cards.names()["nvidia"], "GeForce RTX 5080 Laptop GPU")

    def test_older_nvidia_keeps_an_explicit_larp_choice(self):
        self.fake_machine(NVIDIA_ONLY, where="older", ids=PCI_IDS.replace("5090", "4090"))
        c, _ = self.core(engine=None)
        self.fake_larp_binary(VKX_RUNNER)
        self.assertEqual(c.engine, "vkx")
        c.set_engine("larp")
        self.assertEqual(Core(self.paths).engine, "larp")

    def test_config_alone_does_not_make_an_undetected_card_the_default(self):
        self.machine((), engine=None)
        self.config('card_nvidia = "RTX 5090"\n')
        c = Core(self.paths)
        self.assertEqual(c.engine, "larp")
        self.assertTrue(c.engine_available("vkx")[0])

    def test_nvidia_filter_does_not_change_the_default(self):
        nodes = NVIDIA_ONLY + (("renderD131", "0000:03:00.0", 0x10de, 0x2684),)
        self.fake_machine(nodes, where="two-nv", ids=PCI_IDS + "\t2684  AD102 [GeForce RTX 4090]\n")
        self.fake_larp_binary(VKX_RUNNER)
        for card in ("RTX 4090", "RTX 5090", "NVIDIA"):
            self.config(f'card_nvidia = "{card}"\n')
            self.assertEqual(Core(self.paths).engine, "vkx")

    def test_without_nvidia_the_default_runs_larp_without_a_note(self):
        c = self.machine(AMD_ONLY, engine=None)
        self.assertEqual((c.engine, c.engine_note()), ("larp", ""))
        composed = c.compose(RUN)
        self.assertEqual(composed.set["NATIV64_D3D12"], "larp")
        self.assertFalse(any("chosen" in n for n in composed.notes), composed.notes)

    def test_an_upgrade_runs_vkx_and_a_larp_choice_from_now_on_is_kept(self):
        # A launcher before 1.5.0 saved no engine for larp: an upgraded home has none, or vkx.
        self.paths.own_settings.parent.mkdir(parents=True, exist_ok=True)
        self.paths.own_settings.write_text(json.dumps({"values": {"LARP_FRAME_RATE": "60"}, "extra": ""}))
        c = self.machine(CARDS_HERE, engine=None)
        self.assertEqual(c.engine, "vkx")
        c.set_engine("larp")
        self.assertEqual(json.loads(self.paths.own_settings.read_text())["engine"], "larp")
        c2 = Core(self.paths, runner=c.runner, preparer=c.preparer)
        self.assertEqual(c2.engine, "larp", "kept across launches")

    def test_no_line_when_it_can_run(self):
        c = self.machine(CARDS_HERE)
        c.set_engine("vkx")
        self.assertEqual((c.engine, c.engine_note()), ("vkx", ""))
        c2 = Core(self.paths, runner=c.runner, preparer=c.preparer)
        self.assertEqual(c2.engine, "vkx", "remembered across launches")


class Compose(EngineHome):
    """A run gets only its engine's variables; the other engine's values stay saved."""

    def setUp(self):
        super().setUp()
        self.c = self.machine(CARDS_HERE)
        self.c.store.set_many({"LARP_FRAME_RATE": "60", "LARP_SHARPENING": "0.5", "captures": "on",
                               "NATIV64_VKX_PRESET": "ultra", "NATIV64_VKX_DLSS_FG": "2x",
                               "NATIV64_VKX_CHECKING": "on", "LARP_UPSCALER": "dlss",
                               "LARP_RESOLUTION": "3440x1440"})

    def vars_of(self, ids):
        out = set()
        for sid in ids:
            s = TABLE.by_id(sid)
            if s.var:
                out.add(s.var)
        return out

    def test_a_larp_run_has_no_vkx_variable(self):
        env = self.c.compose(RUN).environ({})
        self.assertEqual(env["NATIV64_D3D12"], "larp")
        self.assertFalse({k for k in env if k.startswith("NATIV64_VKX_")})
        self.assertEqual((env["LARP_FRAME_RATE"], env["LARP_UPSCALER"]), ("60", "dlss"))
        self.assertIn("LD_PRELOAD", env)
        self.assertIn("LARP_CAPTURE", env)

    def test_a_vkx_run_has_no_larp_only_variable(self):
        self.c.set_engine("vkx")
        composed = self.c.compose(RUN)
        env = composed.environ({})
        self.assertEqual(env["NATIV64_D3D12"], "vkx")
        self.assertEqual(self.vars_of(LARP_ONLY) & set(env), set())
        self.assertNotIn("LD_PRELOAD", env)
        self.assertFalse({k for k in env if k.startswith("LARP_CAPTURE")})
        # The shared settings and vkx's own.
        self.assertEqual((env["LARP_UPSCALER"], env["LARP_RESOLUTION"]), ("dlss", "3440x1440"))
        self.assertEqual((env["NATIV64_VKX_PRESET"], env["NATIV64_VKX_DLSS_FG"]), ("ultra", "2x"))
        self.assertEqual(composed.card, "nvidia")
        self.assertEqual(env["NATIV64_GPU"], self.paths.card_name("nvidia"), "vkx's device: the NVIDIA card")
        # The larp values are still saved.
        self.assertEqual(self.c.store.values()["LARP_FRAME_RATE"], "60")

    def test_prompts_and_dualsense_choices_survive_engine_changes(self):
        prompts, triggers, light = "LARP_PROMPTS", "NATIV64_DS_TRIGGERS", "NATIV64_DS_LIGHTBAR"
        for engine in ("larp", "vkx"):
            self.c.set_engine(engine)
            env = self.c.compose(RUN).environ({triggers: "1"})
            self.assertNotIn(prompts, env)
            self.assertNotIn(light, env)
            self.assertEqual(env[triggers], "0")
        for style in ("keys", "playstation", "xbox"):
            for trigger, colour in (("0", "title"), ("1", "title"), ("1", "FF0080"), ("0", "off")):
                selected = {prompts: style, triggers: trigger, light: colour}
                self.c.store.set_many(selected)
                for engine in ("larp", "vkx"):
                    self.c.set_engine(engine)
                    env = self.c.compose(RUN).environ({})
                    self.assertEqual({k: env[k] for k in selected}, selected)
                    self.assertNotIn("NATIV64_RUMBLE", env)

    def test_vkx_interface_defaults_on_and_can_be_switched_off(self):
        var = "NATIV64_VKX_INTERFACE_PLANE"
        self.c.set_engine("vkx")
        self.assertEqual(self.c.compose(RUN).environ({})[var], "on")
        self.c.store.set(var, "off")
        self.assertEqual(self.c.compose(RUN).environ({})[var], "off")
        self.c.set_engine("larp")
        self.assertNotIn(var, self.c.compose(RUN).environ({}))

    def test_vkx_breadcrumbs_reach_only_vkx_runs(self):
        var = "NATIV64_VKX_BREADCRUMBS"
        self.c.set_engine("vkx")
        self.assertEqual(self.c.compose(RUN).environ({})[var], "list")
        for value in ("off", "full"):
            self.c.store.set(var, value)
            self.assertEqual(self.c.compose(RUN).environ({})[var], value)
        self.c.set_engine("larp")
        self.assertNotIn(var, self.c.compose(RUN).environ({}))

    def test_vkx_diagnostics_profile_records_each_operation(self):
        self.c.set_engine("vkx")
        self.c.load_preset("vkx diagnostics")
        run = self.c.compose(RUN)
        env = run.environ({})
        self.assertTrue(run.hang_watch)
        self.assertEqual(env["NATIV64_VKX_BREADCRUMBS"], "full")
        self.assertEqual(env["NATIV64_VKX_CHECKING"], "on")
        self.assertEqual(env["NATIV64_VKX_HUD"], "frame")
        self.assertEqual(env["NATIV64_VKX_FAULT_HISTORY"], "on")
        self.assertEqual(env["NATIV64_VKX_FAULT_CHECKPOINTS"], "on")
        self.assertFalse(any(k.startswith("GFX_") for k in env))
        self.c.load_preset("vkx 1440p DLSS")
        play = self.c.compose(RUN)
        self.assertFalse(play.hang_watch)
        self.assertEqual(play.set.get("NATIV64_VKX_CHECKING", "off"), "off")
        self.assertEqual(play.set.get("NATIV64_VKX_BREADCRUMBS", "list"), "list")

    def test_the_screen_goes_to_both_engines(self):
        self.c.store.set("NATIV64_OUTPUT", "HDMI-A-1")
        self.assertEqual(self.c.compose(RUN).environ({})["NATIV64_OUTPUT"], "HDMI-A-1")
        self.c.set_engine("vkx")
        self.assertEqual(self.c.compose(RUN).environ({})["NATIV64_OUTPUT"], "HDMI-A-1")

    def test_the_extra_line_cannot_switch_the_engine(self):
        self.c.store.set_many({}, extra="NATIV64_D3D12=vkx")
        composed = self.c.compose(RUN)
        self.assertEqual(composed.set["NATIV64_D3D12"], "larp")
        self.assertTrue(any("chosen on the Play page" in w for w in composed.warnings))

    def test_the_header_names_the_engine(self):
        self.c.set_engine("vkx")
        header = self.c.run_compose()(RUN).header
        self.assertTrue(any(h.startswith("engine: vkx (experimental)") for h in header), header)


class Migration(EngineHome):
    """Today's single profile list becomes larp's, after a byte-for-byte backup."""

    def write_todays_layout(self):
        cfg = self.paths.config
        cfg.mkdir(parents=True, exist_ok=True)
        presets = {"Mine": {"values": {"LARP_FRAME_RATE": "60"}, "extra": "FOO=1"}}
        (cfg / "presets.json").write_text(json.dumps(presets, indent=2) + "\n")
        (cfg / "settings.json").write_text(json.dumps({"values": {"LARP_FRAME_RATE": "60"}, "extra": "FOO=1",
                                                       "loaded_profile": "Mine"}))
        return {n: (cfg / n).read_bytes() for n in ("presets.json", "settings.json")}

    def test_existing_profiles_become_larp_profiles_after_a_backup(self):
        before = self.write_todays_layout()
        c = self.machine(CARDS_HERE, engine=None)
        backup = c.engine_backup
        self.assertEqual(backup, self.paths.config / "backup-before-engines")
        self.assertEqual({n: (backup / n).read_bytes() for n in before}, before)
        self.assertTrue((self.paths.config / ENGINE_LAYOUT).is_file())
        self.assertEqual(c.presets_for("larp").user(), {"Mine": {"values": {"LARP_FRAME_RATE": "60"},
                                                                  "extra": "FOO=1"}})
        self.assertEqual(c.presets_for("vkx").user(), {})
        self.assertEqual(c.store.own().loaded_profiles, {"larp": "Mine"})
        self.assertEqual(c.store.engine, "vkx", "an upgrade on an RTX 5090 moves to vkx")
        self.assertEqual((self.paths.config / "presets.json").read_bytes(), before["presets.json"], "not moved")
        # Once.
        c2 = Core(self.paths, runner=c.runner, preparer=c.preparer)
        self.assertIsNone(c2.engine_backup)
        self.assertEqual(sorted(p.name for p in self.paths.config.glob("backup-before-engines*")),
                         ["backup-before-engines"])

    def test_a_new_home_needs_no_backup(self):
        c = self.machine(CARDS_HERE)
        self.assertIsNone(c.engine_backup)
        self.assertTrue((self.paths.config / ENGINE_LAYOUT).is_file())

    def test_an_older_launcher_still_reads_the_larp_profile(self):
        self.write_todays_layout()
        c = self.machine(CARDS_HERE)
        c.load_preset("Mine")
        data = json.loads(self.paths.own_settings.read_text())
        self.assertEqual(data["loaded_profile"], "Mine")


class Profiles(EngineHome):
    def setUp(self):
        super().setUp()
        self.c = self.machine(CARDS_HERE)

    def test_built_in_lists_are_per_engine(self):
        self.assertNotIn("vkx 1440p DLSS", self.c.presets_for("larp").names())
        self.assertEqual(self.c.presets_for("vkx").names()[0], "vkx 1440p DLSS")
        for p in load_profiles().values():
            for sid in p.values:
                self.assertTrue(TABLE.by_id(sid).applies(p.engine), (p.name, sid))

    def test_vkx_recording_choices_and_defaults(self):
        self.c.set_engine("vkx")
        defaults = {"NATIV64_VKX_NO_COMPUTE_BATCH": "auto", "NATIV64_VKX_REEMIT": "off",
                    "NATIV64_VKX_INDIRECT_SENTINEL": "off", "NATIV64_VKX_FAULT_HISTORY": "off",
                    "NATIV64_VKX_FAULT_CHECKPOINTS": "off"}
        for k, value in defaults.items():
            self.assertEqual(self.c.compose(RUN).set[k], value)
            for choice in TABLE.by_id(k).choices:
                self.c.store.set(k, choice.value)
                self.assertEqual(self.c.compose(RUN).environ({})[k], choice.value)
        self.c.set_engine("larp")
        self.assertFalse(defaults.keys() & self.c.compose(RUN).set.keys())

    def test_compatibility_profile_resets_slow_checks_and_uses_custom(self):
        self.c.set_engine("vkx")
        self.c.load_preset("vkx diagnostics")
        self.c.store.set_many({"NATIV64_VKX_SHADERS": "off", "NVPRESENT_ENABLE_SMOOTH_MOTION": "1"},
                              extra="NATIV64_VKX_PIPELINE_CACHE=off")
        self.c.load_preset("vkx RTX 30/40 Compatibility (experimental)")
        e = self.c.compose(RUN).environ({})
        self.assertEqual(e["NATIV64_VKX_REEMIT"], "reported")
        self.assertEqual(e["NATIV64_VKX_INDIRECT_SENTINEL"], "on")
        self.assertEqual(e["NATIV64_VKX_BREADCRUMBS"], "list")
        for k in ("CHECKING", "FAULT_HISTORY", "FAULT_CHECKPOINTS"):
            self.assertEqual(e["NATIV64_VKX_" + k], "off")
        for k in ("NVPRESENT_ENABLE_SMOOTH_MOTION", "NATIV64_VKX_SHADERS", "NATIV64_VKX_PIPELINE_CACHE"):
            self.assertNotIn(k, e)
        self.c.load_preset("vkx 1440p DLSS")
        self.assertEqual(self.c.compose(RUN).set["NATIV64_VKX_REEMIT"], "off")

    def test_shadow_profile_only_changes_batching_even_after_export(self):
        self.c.set_engine("vkx")
        name = "vkx Square shadows (disable batching)"
        exported = self.root / "shadow.json"
        self.c.presets.export_to(name, exported)
        imported = self.c.presets.import_from(exported)
        for profile in (name, imported):
            for shader in ("", "off"):
                self.c.store.set_many({"LARP_RESOLUTION": "3440x1440", "NATIV64_VKX_SHADERS": shader,
                                       "NATIV64_VKX_PRESET": "high", "NATIV64_VKX_NO_COMPUTE_BATCH": "off"},
                                      extra="TEST_SETTING=7")
                before = self.c.store.values()
                self.c.load_preset(profile)
                self.assertEqual(self.c.store.values(), {**before, "NATIV64_VKX_NO_COMPUTE_BATCH": "on"})
                self.assertEqual(self.c.store.extra(), "TEST_SETTING=7")
                self.assertEqual(self.c.compose(RUN).set["NATIV64_VKX_NO_COMPUTE_BATCH"], "on")

    def test_a_vkx_preset_holds_vkx_settings_only_and_its_own_file(self):
        self.c.set_engine("vkx")
        self.c.store.set_many({"NATIV64_VKX_PRESET": "high", "LARP_SHARPENING": "0.5"})
        self.c.presets.save("Fast", self.c.store.snapshot("vkx"))
        saved = json.loads((self.paths.config / "presets-vkx.json").read_text())["Fast"]["values"]
        self.assertEqual(saved["NATIV64_VKX_PRESET"], "high")
        self.assertNotIn("LARP_SHARPENING", saved)
        self.assertNotIn("Fast", self.c.presets_for("larp").names())
        # Loading it leaves larp's values alone.
        self.c.store.set("NATIV64_VKX_PRESET", "low")
        self.c.load_preset("Fast")
        self.assertEqual(self.c.store.values()["NATIV64_VKX_PRESET"], "high")
        self.assertEqual(self.c.store.values()["LARP_SHARPENING"], "0.5")
        self.assertEqual(self.c.store.own().loaded_profiles.get("vkx"), "Fast")

    def test_rename_export_and_import_stay_in_the_engine(self):
        larp = self.c.presets_for("larp")
        larp.save("Mine", {"values": {"LARP_FRAME_RATE": "60"}, "extra": ""})
        larp.rename("Mine", "Ours")
        self.assertEqual(list(larp.user()), ["Ours"])
        with self.assertRaises(ValueError):
            larp.rename("NVIDIA 1080p", "x")
        out = self.root / "ours.json"
        larp.export_to("Ours", out)
        self.assertEqual(json.loads(out.read_text())["engine"], "larp")
        vkx = self.c.presets_for("vkx")
        with self.assertRaises(ValueError) as e:
            vkx.import_from(out)
        self.assertEqual(str(e.exception), "ours.json is a profile of the larp engine. Switch the engine to larp "
                                           "to import it.")
        self.assertEqual(vkx.user(), {})
        self.assertEqual(larp.import_from(out), "Ours (2)")
        bad = self.root / "bad.json"
        bad.write_text("{}")
        with self.assertRaises(ValueError):
            larp.import_from(bad)


class Window(EngineHome):
    def window(self, nodes=CARDS_HERE, runner=VKX_RUNNER, engine="larp"):
        from nativ64_launcher import gui
        self.gui = gui
        self.c = self.machine(nodes, runner, engine=engine)
        self.c.presets_for("larp").save("Mine", {"values": {"LARP_FRAME_RATE": "60"}, "extra": ""})
        self.c.presets_for("vkx").save("MyVkx", {"values": {"NATIV64_VKX_PRESET": "high"}, "extra": ""})
        if getattr(self, "w", None) is None:
            self.addCleanup(self.close)
        else:
            close_window(self.w)
        self.w = gui.MainWindow(self.c)
        self.s = self.w.settings
        self.row = self.w.run_page.profiles
        return self.w

    def close(self):
        if getattr(self, "w", None) is not None:
            close_window(self.w)
        self.w = None

    def tearDown(self):
        # Before the fixture removes its files: the window, then the history page's reload
        # thread, which writes its cache into the temp home.
        self.close()
        for t in threading.enumerate():
            if t is not threading.current_thread() and t.name.endswith("(work)"):
                t.join(10)
        super().tearDown()

    def flip(self, engine):
        i = self.row.engine.findData(engine)
        self.row.engine.setCurrentIndex(i)
        self.row.engine.activated.emit(i)

    def shown(self):
        return {sid for sid, ws in self.s.rows.items() if not ws[0].isHidden()}

    def expected(self, engine):
        return {s.id for s in self.c.table.for_engine(engine)}

    def names(self):
        return [self.s.preset.itemData(i) for i in range(self.s.preset.count())]

    def test_the_switch_is_on_the_play_page_and_flips_the_options(self):
        self.window()
        self.assertTrue(self.w.run_page.isAncestorOf(self.row.engine))
        self.assertEqual([self.row.engine.itemText(i) for i in range(2)], ["larp", "vkx (experimental)"])
        self.assertEqual(self.shown(), self.expected("larp"))
        self.assertFalse(self.shown() & VKX_ONLY)
        self.flip("vkx")
        self.assertEqual(self.c.store.engine, "vkx")
        self.assertEqual(self.shown(), self.expected("vkx"), "the card and larp's own are hidden")
        self.assertFalse(self.shown() & LARP_ONLY)
        self.assertNotIn("card", self.shown())
        self.assertTrue(self.w.run_page.card.isHidden(), "the Play page's card picker too")
        self.flip("larp")
        self.assertEqual(self.shown(), self.expected("larp"))
        self.assertFalse(self.w.run_page.card.isHidden())

    def test_prepare_under_vkx_fills_the_pipeline_store(self):
        from nativ64_launcher import prepare as prep
        from nativ64_launcher.prepare import PrepareError
        self.window()
        tabs, run, page = self.w.tabs, self.w.run_page, self.w.prepare_page
        larp_stamp = self.c.preparer.stamp
        self.flip("vkx")
        self.assertTrue(tabs.isTabVisible(page), "vkx's prepare is the shared port's prebuild")
        self.assertFalse(run.shader_details.isHidden())
        self.assertTrue(run.rebuild.isVisible() is False and page.rebuild.isHidden(), "clearing is larp's")
        self.assertEqual(page.about.text(), self.gui.PreparePage.ABOUT["vkx"])
        self.assertEqual(run.summary.text(), self.gui.FIRST_RUN["vkx"])
        cache = self.c.vkx_pipeline_cache()
        self.assertEqual(self.c.preparer.stamp, cache / "prepare-stamp.txt", "the stamp is beside the store")
        self.w.files_ok = True  # the fixture has no game folder
        self.w.tick()
        self.assertIn("Not prepared yet", run.shaders.text())
        self.assertIn("Nothing cached yet.", run.shaders.text())
        with self.assertRaises(PrepareError):
            self.c.prepare(clear=object())
        # A prebuild that ended: its stamp, as the runner writes it.
        binary = self.w.prepare_binary
        st = binary.stat()
        cache.mkdir(parents=True, exist_ok=True)
        (cache / "pipelines.bin.dat").write_bytes(b"\0" * (2**30 // 4))
        (cache / "prepare-stamp.txt").write_text(
            f"base=vkx\nbinary={binary}\nbinary_size={st.st_size}\nbinary_mtime={int(st.st_mtime)}\n"
            f"host=NVIDIA GeForce {self.c.card()}\nend=done\nfinished={int(st.st_mtime)}\nseconds=640\n"
            "pipelines_made=25400\npipelines_failed=0\npipelines_refused=71\n")
        self.assertEqual(self.c.preparer.readiness(binary), "ready")
        self.w.settings_changed()
        self.w.tick()
        self.assertIn("Prepared for this card. 0 failed. 0.3 GiB cached.", run.shaders.text())
        self.assertIn("25400 shaders built, 0 failed, 71 without a translation, 640 s", page.last.text())
        # The runner's lines.
        p = prep.Progress()
        for line in ("prepare: begin base=vkx threads=30", "prepare: step pipelines total=25471",
                     "prepare: pipelines 1200/25471 made=1190 failed=5 refused=5 compiled=1100 there=30"):
            p.feed(line)
        self.assertEqual(p.status(), "Shaders: 1200 of 25471 (1190 built, 5 failed)")
        p.feed("prepare: end done base=vkx seconds=640 pipelines_made=25400 pipelines_there=0 pipelines_failed=0 "
               "pipelines_refused=71 pipelines_guessed=20000 stages=25471")
        self.assertEqual(p.status(), "Prepare done in 640 s. Shaders: 25400 built, 0 failed, 71 without a translation.")
        self.flip("larp")
        self.assertEqual(self.c.preparer.stamp, larp_stamp)
        self.assertFalse(page.rebuild.isHidden())
        self.assertEqual(run.summary.text(), self.gui.FIRST_RUN["larp"])

    def test_hidden_values_survive_a_round_trip(self):
        self.window()
        self.c.store.set_many({"LARP_FRAME_RATE": "60", "card": "amd"})
        self.flip("vkx")
        self.c.store.set("NATIV64_VKX_DLSS_FG", "3x")
        self.flip("larp")
        values = self.c.store.values()
        self.assertEqual((values["LARP_FRAME_RATE"], values["card"], values["NATIV64_VKX_DLSS_FG"]), ("60", "amd", "3x"))
        self.assertEqual(self.s.combos["LARP_FRAME_RATE"].currentData(), "60")

    def test_the_profile_list_swaps_and_each_side_keeps_its_choice(self):
        self.window()
        self.assertIn("Mine", self.names())
        self.assertNotIn("MyVkx", self.names())
        self.s.preset.setCurrentIndex(self.s.preset.findData("NVIDIA 1080p"))
        self.flip("vkx")
        self.assertEqual(self.names()[0], "vkx 1440p DLSS")
        self.assertEqual(self.names()[-1], "MyVkx")
        self.assertEqual(self.row.preset.currentData(), "vkx 1440p DLSS", "its first, the first time")
        self.s.preset.setCurrentIndex(self.s.preset.findData("MyVkx"))
        self.flip("larp")
        self.assertEqual(self.s.preset.currentData(), "NVIDIA 1080p")
        self.assertEqual(self.row.preset.currentData(), "NVIDIA 1080p")
        self.flip("vkx")
        self.assertEqual(self.s.preset.currentData(), "MyVkx")
        self.assertIn("vkx (experimental)", self.s.profile_list.text())

    def test_off_while_a_run_is_up_and_disabled_with_a_reason(self):
        self.window()
        self.row.set_run_up(True)
        self.assertFalse(self.row.engine.isEnabled())
        self.assertIn("when the run has ended", self.row.engine_note.text())
        self.row.set_run_up(False)
        self.assertTrue(self.row.engine.isEnabled())
        self.window(nodes=AMD_ONLY)
        item = self.row.engine.model().item(self.row.engine.findData("vkx"))
        self.assertFalse(item.isEnabled())
        self.assertEqual(self.row.engine_note.text(), "vkx (experimental): needs an NVIDIA graphics card")

    def test_the_fallback_line_shows_on_the_play_page(self):
        self.fake_machine(nodes=AMD_ONLY, where="sys-fb")
        Core(self.paths).store.set_engine("vkx")
        self.window(nodes=AMD_ONLY, engine=None)
        self.assertEqual(self.row.engine.currentData(), "larp")
        self.assertIn("this session uses larp", self.row.engine_note.text())

    def test_the_import_of_another_engines_profile_is_refused(self):
        from unittest.mock import patch
        self.window()
        out = self.root / "mine.json"
        self.c.presets_for("larp").export_to("Mine", out)
        self.flip("vkx")
        with patch.object(self.gui.QtWidgets.QMessageBox, "warning") as warn:
            self.assertIsNone(self.s.import_profile(out))
        self.assertIn("profile of the larp engine", warn.call_args[0][2])
        self.assertNotIn("Mine", self.names())

    def test_nothing_clipped_at_the_minimum_window_size(self):
        from PySide6 import QtWidgets
        for nodes, engine in ((CARDS_HERE, "vkx"), (AMD_ONLY, "larp")):
            with self.subTest(engine=engine):
                self.window(nodes=nodes)
                if engine == "vkx":
                    self.flip("vkx")
                self.assertLessEqual(self.w.minimumSizeHint().width(), 900)
                self.w.show()
                self.w.resize(self.w.minimumSizeHint())
                self.w.tabs.setCurrentIndex(0)
                QtWidgets.QApplication.processEvents()
                combo = self.row.engine
                self.assertTrue(combo.isVisible())
                self.assertGreaterEqual(combo.width(), combo.minimumSizeHint().width())
                note = self.row.engine_note
                if note.text():
                    self.assertGreaterEqual(note.height(), note.heightForWidth(note.width()))
                for b in self.w.run_page.findChildren(QtWidgets.QPushButton):
                    if b.isVisible():
                        self.assertGreaterEqual(b.width(), b.sizeHint().width(), b.text())


if __name__ == "__main__":
    unittest.main()
