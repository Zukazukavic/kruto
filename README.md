# nativ64 for Linux

This repository builds a native Linux port of an Xbox Series title from source. The title's
own x86-64 code runs as a Linux process. Wine, Proton and virtual machines are not involved.
This repository does not hold game files and it does not explain how to get or decrypt them.

The port has been tested on one machine with two graphics cards (see [Tested on](#tested-on)).

## How it works

```mermaid
flowchart TD
    files["Title files"] --> loader["nativ64-run<br/>loads the executable"]
    loader --> title["Title code<br/>as a Linux process"]
    title --> host["System services<br/>sound, input, files, threads"]
    title --> larp["larp<br/>Xbox D3D12 to D3D12"]
    larp --> vkd3d["vkd3d-proton<br/>D3D12 to Vulkan"]
    vkd3d --> gpu["Vulkan driver and GPU"]
```

An Xbox Series title is an x86-64 executable in the Windows PE format. A PC processor runs
its code directly. What a PC lacks is everything around it: the console's system libraries,
its version of Direct3D 12 and its GPU.

1. **Loader.** `nativ64-run` (Rust, in `nativ64/`) maps the executable, links its imports and
   handles exceptions the way Windows does.
2. **System services.** The Xbox and Windows functions the title calls are written for Linux
   in Rust: memory, threads, files, the C runtime, input, audio and the Xbox-specific APIs.
3. **Renderer.** The title draws with the console's Direct3D 12 and ships shaders compiled for
   the console's AMD GPU. larp (in `larp-native/`), a fork of the VIctory renderer, turns
   those commands and shaders into standard Direct3D 12. nativ64 links it in.
4. **Direct3D 12 on Vulkan.** [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton)
   is built as an ordinary Linux library with a few patches of ours (`patches/vkd3d-proton/`)
   and turns Direct3D 12 into Vulkan.
5. **Window and sound.** The window is a Wayland surface (`native-d3d12/dxgi-wayland`). Sound
   goes to PipeWire or PulseAudio.

A Python and Qt launcher picks the settings, keeps one built-in profile per graphics card,
prepares the shader cache and starts runs.

## Current state

- The latest recorded NVIDIA run had a median of 36 to 39 fps in the world at 1920x1080
  with a 60 fps cap. The RX 9070 XT ran an earlier build. Nobody has tested the new
  AMD profile in play yet.
- larp's performance panel shows the frame rate, frame times, 1% and 0.1% lows, GPU load and
  memory in the top left corner. Both profiles turn it on, and F9 hides it.
- F10 opens larp's settings menu. With the launcher's "Cheats" setting on
  (`NATIV64_CHEATS=1`) its last page has a few single-player cheats: health, the wanted
  level, the weather, the clock, money and a handful of vehicles. It is off by default.
- Larp is the only renderer. Open the launcher's Help tab for the guide. The profiles are
  `larp NVIDIA`, `larp AMD` and `diagnostics`.
- Upscaler defaults to Off, which keeps the game's upscaler. DLSS uses NGX on NVIDIA cards.
  FSR 3.1.6 uses FidelityFX on any vendor's card. Both native paths are experimental.
- Resolution sets the scene size. Upscaler render scale sets the fraction of each dimension
  larp renders before upscaling. Some HUD elements keep their original resolution.
- With DLSS or FSR selected, choose MVFG and a multiplier to generate frames from motion
  vectors. This does not change the simulation rate. MVFG is separate from Smooth Motion.

Known issues:

- A cold start can take about 12 minutes while every shader is translated and every
  pipeline is built. larp holds the input until its pipelines are ready. The launcher's
  Prepare does the shader part ahead of time. Later starts reuse the translated shaders and the
  driver's pipeline cache.
- One run on the AMD card crashed after about 8 minutes. We are looking into it.
- Some hitches remain when the title meets a pipeline for the first time.
- The profiles keep every pipeline in memory (`LARP_KEEP_ALL=1`), about 11 GB of RAM. A run
  is capped at 48 GB (`NATIV64_MEMORY_MAX`).
- On NVIDIA, vkd3d-proton's descriptor heap path draws red lines where surfaces meet. The
  profile turns that path off (`VKD3D_CONFIG=fault,no_descriptor_heap`). On AMD the same path
  deforms character mouths, and the AMD profile turns it off too.
- Only the two cards above have been tried. Other cards, smaller amounts of RAM and other
  distributions may well have problems.

## Tested on

- NVIDIA GeForce RTX 5090 (driver 620.85.02) and AMD Radeon RX 9070 XT (Mesa radv), in one
  machine
- AMD Ryzen 9 9950X3D2, 192 GB of RAM
- CachyOS, KDE Plasma on Wayland

## Requirements

- For the release: glibc 2.44 or newer, so a rolling distribution. Building from source has
  no such limit.
- Your own copy of the title, unpacked: the folder that holds its `MicrosoftGame.config` and
  the executable that file names.
- x86-64 Linux with a Wayland session. systemd is used to cap a run's memory.
- A Vulkan GPU with current drivers.
- PipeWire or PulseAudio.
- Python 3.11 or newer for the launcher, and PySide6 for its window. The command line works
  without PySide6.
- RAM: plan for 32 GB or more. Nobody has measured the minimum.

## Use the release

A tarball built on the tested system needs glibc 2.44 or newer, so it runs only on rolling distributions
such as Arch, CachyOS or openSUSE Tumbleweed. `ldd --version` shows your glibc. On anything
older, build from source instead.

```
tar -xf nativ64-linux-1.0.0-x86_64.tar.zst
cd nativ64-linux-1.0.0-x86_64
./run.sh --self-check
```

`--self-check` reads no game files. It checks that the binaries start, that every library
they need is found, and that the Vulkan loader, a Vulkan driver, Wayland and the launcher
are there. [RELEASE-NOTES.md](RELEASE-NOTES.md) lists what changed and what is known to break.

The tarball carries everything the port needs apart from glibc, the graphics driver and the
Vulkan loader: nativ64-run, vkd3d-proton, dxil-spirv, the DirectX Shader Compiler library and
the C++ runtime it was built with (used only when the system's is older).

## Point it at your game files

Tell the launcher where the game folder is. Write `~/.config/nativ64-launcher/config.toml`:

```toml
game_dir = "/path/to/the/game"   # the folder with MicrosoftGame.config
```

`run.sh` picks the first NVIDIA card and the first AMD card it finds by PCI vendor, and
`./run.sh --self-check` names them. The launcher's "Graphics card" setting chooses between
the two. To pick another card, give a part of its name in the same file:

```toml
card_nvidia = "RTX 4080"
card_amd = "RX 7900"
```

For an AMD card the text must appear both in the Vulkan device name (`vulkaninfo --summary`)
and in the PCI name (`lspci`).

`--game-dir DIR` on the command line overrides `game_dir` for one call.

## First run

```
./run.sh --load-preset "larp NVIDIA"   # or "larp AMD"
./run.sh --check                       # loads the executable, runs none of it, opens no window
./run.sh --prepare                     # translates the shaders ahead of time (optional)
./run.sh                               # the launcher's window; press Play
```

`./run.sh --play` starts a run without the window. `./run.sh --help` lists every option.

Settings live in `~/.config/nativ64-launcher/`, caches and run logs in
`~/.local/state/nativ64-launcher/`, saves in `~/.local/share/nativ64/`.
`./run.sh --zip-logs` packs the newest run's logs for a bug report, with your user name
masked. [nativ64/docs/launcher.md](nativ64/docs/launcher.md) describes the launcher in full.

## Build from source

`./build.sh check` lists any missing tool with its package name on Arch, Fedora and
Debian/Ubuntu. You need Rust (rustup, or Rust 1.88 or newer from your distribution), a C and
C++ compiler, meson, ninja, cmake, glslang, `widl` (Arch: `wine`, Fedora: `wine-devel`,
Debian/Ubuntu: `wine64-tools`), Vulkan and zlib development headers, git, curl, Python 3.11 and binutils.

```
git clone <this repository>
cd <its folder>
./build.sh
./run.sh --self-check
```

`build.sh` does this, and a second run redoes only what changed:

1. installs the pinned Rust toolchain (`rust-toolchain.toml`) with rustup, or checks yours;
2. downloads the `windows` Rust crates from crates.io and applies
   `native-d3d12/patches/windows-rs/`;
3. clones vkd3d-proton at a pinned commit with its submodules, applies
   `patches/vkd3d-proton/` and builds it (`prefix-diag2`; `--vkd3d all` adds the other builds
   the launcher offers);
4. builds dxil-spirv from vkd3d-proton's submodule;
5. fetches larp's replacement shaders (HLSL) from upstream larp at a pinned commit and checks
   them against the pinned git tree id;
6. downloads the DirectX Shader Compiler release v1.9.2609 (checksum pinned), which compiles
   those shaders;
7. reads the Linux NGX headers and static library from [NVIDIA/DLSS](https://github.com/NVIDIA/DLSS)
   at v310.9.16, and the FSR 3.1.6 sources from [FidelityFX SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK)
   at v2.4.0. It checks both tag commits. DXC compiles the FSR shader permutations;
8. builds `nativ64-run` with larp, and a second one with larp's diagnostics
   (`--no-diagnostics` skips it);
9. stages everything with the launcher in `build/stage`, laid out as the release.

Options and variables: `./build.sh --help`. `JOBS=8` limits parallel jobs,
`CARGO_TARGET_DIR` moves cargo's output, `VKD3D_SRC` uses a local vkd3d-proton clone,
`LARP_SRC` a local larp clone and `DXC` an existing Linux dxc.
Set `LARP_DLSS_SDK` to a DLSS checkout
and `LARP_FSR_SDK` to `Kits/FidelityFX` in a FidelityFX checkout to build without fetching either SDK.
DLSS uses driver-installed NGX models. The build does not bundle them. It never downloads or reads game files.

`./package.sh` makes the release tarball in `dist/` from `build/stage`. It bundles the
libraries the binaries need that are not part of glibc, the graphics driver or the Vulkan
loader, and it refuses to package a file that holds a path of the build machine.

## Repository layout

| Folder | What it is |
| --- | --- |
| `nativ64/` | The loader, the system services (`crates/nativ64`, `nativ64-gpu`, `nativ64-loader`), the glue to larp (`crates/nativ64-larp`) and the launcher |
| `larp-native/` | The larp crates nativ64 builds, ported to Linux. larp's replacement shaders are fetched by `build.sh` |
| `native-d3d12/` | `dxgi-wayland` (DXGI on a Wayland surface) and the patches to the `windows` crates |
| `patches/vkd3d-proton/` | Our vkd3d-proton patches: `diag2` (fault reports, pipeline statistics), `scratch-counts`, `bigheap` |
| `scripts/run-title.sh` | Starts `nativ64-run` on the title; the launcher calls it |
| `build.sh`, `package.sh`, `run.sh`, `packaging/` | Build, release and run scripts |

## Licences

Larp and the code copied from it use GPL-3.0-or-later. Other components keep their own
licences. NGX is proprietary. See [LICENSES.md](LICENSES.md) before distributing a binary.

## Credits

- [Ybucaille/nativ64](https://github.com/Ybucaille/nativ64), where the loader and system
  services started.
- [VIctory](https://github.com/Marvisak/VIctory) and its forks, and
  [larp](https://github.com/gamingwithhomie/larp) with its contributors and its AMD fork. The
  renderer is their work, ported to Linux.
- [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton) and
  [dxil-spirv](https://github.com/HansKristian-Work/dxil-spirv).
- Microsoft's [DirectX Shader Compiler](https://github.com/microsoft/DirectXShaderCompiler) and
  AMD's [D3D12 Memory Allocator](https://github.com/GPUOpen-LibrariesAndSDKs/D3D12MemoryAllocator).
