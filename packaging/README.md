# nativ64 for Linux, release build

A native Linux port of an Xbox Series title. It runs the title's own code as a Linux process,
with no Wine or Proton, from game files you supply. This folder holds no game files.

## Check it

```
./run.sh --self-check
```

It reads no game files. It checks that the binaries start, that the libraries they need are
found, and that the Vulkan loader, a Vulkan driver, display libraries and the launcher are there.
This release needs glibc 2.44 or newer (`ldd --version` shows yours), so a rolling
distribution. `RELEASE-NOTES.md` lists what works and what is known to break.

## Point it at your game files

Write `~/.config/nativ64-launcher/config.toml`:

```toml
game_dir = "/path/to/the/game"   # the folder with MicrosoftGame.config
```

`run.sh` picks the first NVIDIA card and the first AMD card by PCI vendor, and
`./run.sh --self-check` names them. To pick another card, add `card_nvidia = "RTX 4080"` or
`card_amd = "RX 7900"` (a part of its name, found both in the Vulkan device name and in
`lspci`).

## Play

```
./run.sh --load-preset "NVIDIA 1080p DLSS"   # or "AMD 1080p FSR"
./run.sh --check                       # loads the executable, runs none of it, opens no window
./run.sh --prepare                     # translates the shaders ahead of time (optional)
./run.sh                               # the launcher's window; press Play
```

A cold start can take about 12 minutes: every shader is translated and every pipeline
built, and the title takes no input until that is done. In game, F9 shows the performance panel and
F10 opens larp's settings menu.

The launcher keeps settings in `~/.config/nativ64-launcher/`, run logs and caches in
`~/.local/state/nativ64-launcher/` and saves in `~/.local/share/nativ64/`.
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
