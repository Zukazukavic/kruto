# nativ64 for Linux, release build

A native Linux port of an Xbox Series title. It runs the title's own code as a Linux process,
with no Wine or Proton, from game files you supply. This folder holds no game files.

## Quick start

You do not need `build.sh`. From this unpacked folder:

1. Create `~/.config/nativ64-launcher/` if needed and write `config.toml` there:

   ```toml
   game_dir = "/path/to/the/game"   # the folder containing MicrosoftGame.config
   ```

   This is the only file you need to edit.
2. Optionally run `./run.sh --self-check`. It checks the package without reading game files.
   The card lines list what it found. One vendor is enough. Leave `card_nvidia` and `card_amd`
   unset unless you need to choose between several cards from the same vendor.
3. Run `./run.sh` to open the launcher. On **Settings**, choose **Graphics card** and load a
   profile for your card and screen. The launcher starts on NVIDIA, even on an AMD-only machine.
   It does not switch on its own. Set **Graphics card** to **AMD** and load an AMD profile
   before you press Prepare or Play. Set the upscaler, render scale and frame cap here rather
   than editing files or setting environment variables.
4. On **Prepare**, press **Prepare** to translate shaders. This is optional and reduces
   first-run stutter. Prepare again after changing cards.
5. On **Run**, press **Play**.

The tarball needs glibc 2.44 or newer. `ldd --version` shows your version.

A cold start can take about 12 minutes: every shader is translated and every pipeline
built, and the title takes no input until that is done. In game, F9 shows the performance panel and
F10 opens larp's settings menu.

The launcher keeps settings in `~/.config/nativ64-launcher/`, run logs and caches in
`~/.local/state/nativ64-launcher/` and saves in `~/.local/share/nativ64/`.

## Reporting a problem

For crash or freeze reports, load `NVIDIA diagnostics` or `AMD diagnostics` first.
See [Reporting a problem](GUIDE.md#reporting-a-problem).
`./run.sh --zip-logs` packs the newest run's logs for a bug report. `./run.sh --help` lists
every option.

## What is in here

- `nativ64/target/larp/release/nativ64-run`: the loader with the larp renderer, and
  `nativ64/target/larp-diag/` the same with larp's diagnostics
- `lib/vkd3d/`: vkd3d-proton builds; `lib/dxil-spirv/`, `lib/dxc/`: dxil-spirv and the DirectX
  Shader Compiler library; `lib/deps/`: the C++ runtime it was built with, used only when the
  system's is older (`NATIV64_SYSTEM_LIBS=0` or `1` forces one or the other)
- `lib/fsr4/`: the FSR 4 (experimental) sidecar, models and shaders. AMD FSR presets use
  it by default and fall back to FSR 3.1. Choose FSR 3.1 directly to skip the sidecar.
- `nativ64/target/shader-replace/`: larp's replacement shaders, compiled
- `nativ64/launcher/`: the launcher; `scripts/run-title.sh`: what it starts
- `LICENSE`, `LICENSES.md`, `licenses/`: the licences. NGX has separate NVIDIA terms.

See `GUIDE.md` for display, input and save settings. The sources and build scripts are in the repository.
