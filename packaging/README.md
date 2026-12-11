# nativ64 for Linux, release build

A native Linux port of an Xbox Series title. It runs the title's own code as a Linux process,
with no Wine or Proton, from game files you supply. This folder holds no game files.

## Requirements

- The tarball needs glibc 2.44 or newer. `ldd --version` shows your version.
- Python 3.11 or newer for the launcher.
- PySide6 for the launcher window. Install it with the command for your distribution:
  - Arch/CachyOS: `sudo pacman -S pyside6`
  - Fedora: `sudo dnf install python3-pyside6`
  - Debian/Ubuntu: `sudo apt install python3-pyside6.qtwidgets`
  - Other distributions: `python3 -m pip install --user PySide6`

`./run.sh --self-check` reports whether PySide6 is present. The command line works without it.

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
3. Run `./run.sh` to open the launcher. It opens on **Play**. Choose the **Engine** and a
   profile for your card and screen, then press **Load**. On NVIDIA the default engine is
   **vkx** (the direct-Vulkan renderer); on AMD it is **larp**. The launcher starts on NVIDIA,
   even on an AMD-only machine: set **Graphics card** to **AMD** (Settings) and load an AMD
   profile before you press Prepare or Play. Set the upscaler, render scale and frame cap in
   Settings rather than editing files or setting environment variables.
4. On **Prepare** (Settings > Advanced), press **Prepare** to build the shader cache. This is
   optional and reduces first-run stutter. Prepare again after changing cards.
5. On **Play**, press **Play**.

A cold start can take several minutes while shaders and pipelines build, and the title takes
no input until that is done. Under vkx a corner indicator shows shaders building and F9 steps
the performance overlay; under larp F9 shows the performance panel and F10 opens larp's
settings menu. See GUIDE.md's [Two engines](GUIDE.md#two-engines).

The launcher keeps settings in `~/.config/nativ64-launcher/`, run logs and caches in
`~/.local/state/nativ64-launcher/` and saves in `~/.local/share/nativ64/`.

The edition's offline add-ons are on by default: on first start `run.sh` seeds
`~/.config/nativ64-launcher/owned-addons.txt` with the edition's store IDs, and the offline
store reports them owned. To play without them, choose **Base game only** under
**Settings > Advanced > Add-ons > Offline add-ons**.

## Reporting a problem

For crash or freeze reports, load `NVIDIA diagnostics` or `AMD diagnostics` first.
See [Reporting a problem](GUIDE.md#reporting-a-problem).
`./run.sh --zip-logs` packs the newest run's logs for a bug report. `./run.sh --help` lists
every option.

## What is in here

- `nativ64/target/larp/release/nativ64-run`: the loader with the larp and vkx renderers, and
  `nativ64/target/larp-diag/` the same with larp's diagnostics
- `lib/vkd3d/`: vkd3d-proton builds; `lib/dxil-spirv/`, `lib/dxc/`: dxil-spirv and the DirectX
  Shader Compiler library; `lib/deps/`: the C++ runtime it was built with, used only when the
  system's is older (`NATIV64_SYSTEM_LIBS=0` or `1` forces one or the other)
- `lib/fsr4/`: the FSR 4 (experimental) sidecar, models and shaders. AMD FSR presets use
  it by default and fall back to FSR 3.1. Choose FSR 3.1 directly to skip the sidecar.
- `nativ64/target/shader-replace/`: larp's replacement shaders, compiled
- `lib/vkx-shaders/`: the donated renderer's custom shader pack (vkx **Shaders = Custom**)
- `lib/dlss-nr/`: drop-in folder for your own `nvngx_dlssnr.dll` (DLSS 5 neural rendering; not
  bundled — NVIDIA's binary, no redistribution licence). See GUIDE.md.
- `nativ64/launcher/`: the launcher; `scripts/run-title.sh`: what it starts
- `owned-addons.txt`: the edition's add-on store IDs, seeded into the launcher's config by `run.sh`
- `LICENSE`, `LICENSES.md`, `licenses/`: the licences. NGX has separate NVIDIA terms.

See `GUIDE.md` for display, input and save settings. The sources and build scripts are in the repository.
