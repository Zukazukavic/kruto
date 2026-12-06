"""One object over everything the GUI and the CLI use."""

from __future__ import annotations

from typing import Callable

from . import compose as comp
from . import engine
from . import paths as paths_mod
from .history import Cache
from .prepare import PrepareError, PrepareRecord, Preparer, PrepareSkipped
from .runs import RunError, RunRecord, Runner
from .settings import Presets, Store, Table, load_table


class Core:
    def __init__(self, paths: paths_mod.Paths | None = None, runner: Runner | None = None,
                 table: Table | None = None, preparer: Preparer | None = None):
        self.paths = paths or paths_mod.load()
        self.table = table or load_table()
        self.store = Store(self.table, self.paths.victory_settings, self.paths.own_settings)
        self.presets = Presets(self.paths.presets)
        self.runner = runner or Runner(self.paths)
        self.preparer = preparer or Preparer(self.paths)
        self.preparer.base = self.base  # its lock, stamp and binary follow the chosen engine
        self.preparer.card = self.card  # and its stamp's card the chosen card
        self.cache = Cache(self.paths.own_state / "history-cache.json")

    def compose(self, run_dir: str = comp.RUN_DIR) -> comp.Composed:
        c = comp.compose(self.paths, self.table, self.store.file_lines(), self.store.values(),
                         self.store.extra(), run_dir)
        c.notes += engine.warnings(c)
        return c

    def base(self) -> str:
        """The renderer base of the chosen engine: "larp", or "victory" for Native Vulkan."""
        return engine.base(self.compose())

    def card(self) -> str:
        """The NATIV64_GPU a run gets: the Graphics card setting's name, or the extra line's
        (left out: run-native.sh's)."""
        return self.compose().set.get("NATIV64_GPU") or comp.RUN_NATIVE_GPU

    def run_compose(self) -> Callable[[str], comp.Composed]:
        """`compose` for a run. With the larp base the first call checks that its binary is
        there, and every call names it in run.env's header. With Native Vulkan the first call
        also finds the binary that has that engine (once), and every call puts it in
        NATIV64_RUN. A composition with errors comes back as it is (the run does not start)."""
        found: list[tuple] = []

        def make(run_dir: str) -> comp.Composed:
            c = self.compose(run_dir)
            if c.errors:
                return c
            if engine.larp(c):
                if not found:
                    try:
                        found.append(engine.larp_binary(self.paths, c))
                    except engine.EngineError as e:
                        raise RunError(str(e)) from e
                engine.use_larp(c, *found[0])
                c.header += [f"warning: {w}" for w in engine.warnings(c)]
                return c
            if not found:
                try:
                    found.append(engine.resolve(self.paths, c))
                except engine.EngineError as e:
                    raise RunError(str(e)) from e
            engine.use(c, *found[0])
            c.header += [f"warning: {w}" for w in engine.warnings(c)]
            return c
        return make

    def default_compose(self, run_dir: str = comp.RUN_DIR) -> comp.Composed:
        return comp.defaults(self.paths, self.table, run_dir)

    def differences(self, composed: comp.Composed | None = None) -> list[str]:
        composed = composed or self.compose()
        run_dir = composed.set.get("VICTORY_CAPTURE", "").removesuffix("/frames") or comp.RUN_DIR
        return comp.differences(composed, self.default_compose(run_dir))

    def play(self) -> RunRecord:
        if self.preparer.running():
            raise RunError("a prepare is running: play once it has ended")
        return self.runner.start(self.run_compose(), self.differences)

    def check(self, base_env: dict | None = None) -> tuple[int, str]:
        """The windowless import check with the chosen engine's binary: (exit code, output).
        A missing binary or a composition with errors is code -1 and the reason."""
        c = self.compose()
        if c.errors:
            return -1, "\n".join(c.errors)
        try:
            binary, _ = (engine.larp_binary(self.paths, c) if engine.larp(c)
                         else engine.resolve(self.paths, c, base_env))
        except engine.EngineError as e:
            return -1, str(e)
        return self.runner.check({"NATIV64_RUN": str(binary), "NATIV64_D3D12": c.set.get("NATIV64_D3D12", ""),
                                  comp.ENGINE_VAR: c.set[comp.ENGINE_VAR]}, base_env)

    def run_up(self) -> bool:
        return bool(self.runner.title_up()) or self.current_run() is not None

    def prepare(self, pipelines: str = "used") -> PrepareRecord:
        """`nativ64-run --prepare` with the environment of the next run."""
        c = self.compose()
        skipped = engine.prepare_skipped(c)
        if skipped:
            raise PrepareSkipped(skipped)
        if engine.larp(c) and self.preparer.command is None:
            try:
                engine.larp_binary(self.paths, c)
            except engine.EngineError as e:
                raise PrepareError(str(e)) from e
        try:
            return self.preparer.start(c, pipelines, run_up=self.run_up())
        except OSError as e:
            raise PrepareError(f"could not start the prepare: {e}") from e

    def current_run(self) -> RunRecord | None:
        rec = self.runner.current()
        return rec if self.runner.running(rec) else None
