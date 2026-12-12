# nativ64 for Linux

This repository builds a native Linux port of an Xbox Series title from source. The title's
own x86-64 code runs as a Linux process. Wine, Proton and virtual machines are not involved.
This repository does not hold game files and it does not explain how to get or decrypt them.

**1.5.5-rc1 is a test build.** See [Tested on](#tested-on) and [Known issues](#known-issues).

## Quick start

Use the release AppImage or the tarball. You do not need `build.sh` unless you are building from
source.

The AppImage includes glibc, Python, PySide6 and the Vulkan loader. Install your graphics
driver and FUSE (`fuse3`), then download the AppImage and its `.sha256` file. Run:

```sh
sha256sum -c nativ64-linux-1.5.5-rc1-x86_64.AppImage.sha256
chmod +x nativ64-linux-1.5.5-rc1-x86_64.AppImage
./nativ64-linux-1.5.5-rc1-x86_64.AppImage
```

It opens the launcher. Skip to **Choose game folder** below. Every option of `run.sh` works on the AppImage
too, for example `./nativ64-linux-1.5.5-rc1-x86_64.AppImage --self-check`.

The tarball needs glibc 2.44 or newer, Python 3.11 and PySide6 from your distribution:

1. Download the tarball and its `.sha256` file into the same folder. Check and unpack it:

   ```sh
   sha256sum -c nativ64-linux-1.5.5-rc1-x86_64.tar.zst.sha256
   tar -xf nativ64-linux-1.5.5-rc1-x86_64.tar.zst
   cd nativ64-linux-1.5.5-rc1-x86_64
   ```

2. Run `./run.sh` to open the launcher. It opens on **Play**. Use the sidebar for settings.
   - On **Play**, click **Choose game folder…** and pick the folder that contains
     `MicrosoftGame.config`. The launcher remembers it (it writes `game_dir` to
     `~/.config/nativ64-launcher/config.toml` for you).
   - Choose a profile for your card and screen, then **Load**. The launcher defaults to **vkx**
     on detected NVIDIA cards and **larp** otherwise. If you already chose an
     engine on **Play**, the launcher keeps your choice. See [Two engines](#two-engines).
   - **Prepare** (Settings > Advanced) builds the shader cache ahead of play — optional, and it
     reduces first-run stutter. Prepare again after changing cards.
   - **Saves** (Settings > Advanced) imports saves from a Wine prefix.
   - Choose your graphics card, upscaler, render scale and frame cap in **Settings**.
   - Press **Play**.

   Optionally run `./run.sh --self-check` first: it lists the NVIDIA and AMD cards it found and
   checks the package without reading any game files. One vendor is enough.

DLSS 5 neural rendering needs your own `nvngx_dlssnr.dll` drop-in; see
[DLSS 5 neural rendering](#dlss-5-neural-rendering-drop-in).

See [hardware settings](#choosing-settings-for-your-hardware), [Reporting a problem](#reporting-a-problem)
or [Known issues](#known-issues). To compile the port yourself, see [Build from source](#build-from-source).

## How it works

```mermaid
flowchart TD
    files["Title files"] --> loader["nativ64-run<br/>loads the executable"]
    loader --> title["Title code<br/>as a Linux process"]
    title --> host["System services<br/>sound, input, files, threads"]
    title --> engine{"Engine"}
    engine -->|"vkx (NVIDIA default)"| vkx["vkx<br/>console D3D12 straight to Vulkan"]
    engine -->|"larp (all other cards)"| larp["larp<br/>Xbox D3D12 to D3D12"]
    larp --> vkd3d["vkd3d-proton<br/>D3D12 to Vulkan"]
    vkx --> gpu["Vulkan driver and GPU"]
    vkd3d --> gpu
```

An Xbox Series title is an x86-64 executable in the Windows PE format. A PC processor runs
its code directly. What a PC lacks is everything around it: the console's system libraries,
its version of Direct3D 12 and its GPU.

1. **Loader.** `nativ64-run` (Rust, in `nativ64/`) maps the executable, links its imports and
   handles exceptions the way Windows does.
2. **System services.** The Xbox and Windows functions the title calls are written for Linux
   in Rust: memory, threads, files, the C runtime, input, audio and the Xbox-specific APIs.
3. **Renderer.** The title draws with the console's Direct3D 12 and ships shaders compiled for
   the console's AMD GPU. Two renderers handle this. **vkx** (in `vkx-native/`, donated by the
   shared port's author) translates the console's commands and shaders straight to Vulkan; it
   is the default on detected NVIDIA cards. **larp** (in `larp-native/`) turns them into
   standard Direct3D 12. It is the default elsewhere. See [Two engines](#two-engines).
4. **Direct3D 12 on Vulkan (larp).** [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton)
   is built as an ordinary Linux library with a few patches of ours (`patches/vkd3d-proton/`)
   and turns Direct3D 12 into Vulkan. vkx skips this step and draws Vulkan directly.
5. **Window and sound.** The window is a Wayland surface, or an X11 window on an Xorg
   session (`native-d3d12/dxgi-wayland`). Sound goes to PipeWire or PulseAudio.

The Python and Qt launcher loads presets, prepares the shader cache and starts runs.

## Two engines

The port has two renderers. Choose the engine on **Play**; the choice is saved.

- **vkx** translates console D3D12 directly to Vulkan. On a system with a detected NVIDIA
  card and a runner that includes vkx, the launcher selects it by default. This includes
  laptops and cards whose model name the launcher cannot identify. A default is not a
  guarantee that the card or driver supports every feature.
- **larp** runs standard D3D12 through vkd3d-proton. It remains the default on systems without
  a detected NVIDIA card. To switch back, choose **larp** on Play and load a profile for your card.

The launcher remembers your explicit choice. For normal play, choose `vkx 1080p DLSS`,
`vkx 1440p DLSS` or `vkx 4K DLSS` to match your screen. `vkx 1440p DLSS 5` needs the
[neural rendering library](#dlss-5-neural-rendering-drop-in).

Under **Settings > Graphics > vkx (experimental)**:

- **Shaders** defaults to Custom. **Compute batching** defaults to Auto, which allows batching
  with Custom shaders and disables it with Translated. If you see square shadows with Custom,
  try **Disabled** and restart in the same scene. The `vkx Square shadows (disable batching)`
  profile makes only this change. It keeps your Extra variables, which take priority over the
  dropdown. You don't need to rerun Prepare for this test.
- **Graphics state refresh** defaults to Off. For black menus or missing objects, try
  **Compatibility**. **Full** refreshes shader parameters before the current draw. Both can
  reduce performance.
- **Indirect dispatch validation** skips and logs excessive work counts. It can affect batching
  and leave objects missing. Leave it off for normal play.

The `vkx RTX 30/40 Compatibility (experimental)` profile combines Compatibility refresh and
indirect validation with Custom shaders at 1080p SDR. It turns off the 4K interface and sets a
60 fps cap. Save your current settings as a preset before loading it. If vkx cannot start, try larp.

At resolutions other than 3840x2160, vkx draws menus and the HUD at 4K and scales them to fit.
If the interface disappears, turn off **4K interface** under **Graphics > vkx**. To try HDR on
a Wayland desktop, set **HDR** to **On**. Auto and Off leave window selection to SDL.

### Custom shaders

vkx loads the donated renderer's built shaders from `lib/vkx-shaders/` (**Shaders = Custom**,
the default). They draw the car glass and the rest correctly. Set **Shaders = Translated** to
make vkx translate every program itself instead. Without the pack vkx also translates
everything.

### DLSS 5 neural rendering (drop-in)

vkx can use NVIDIA's DLSS 5 neural rendering library. The release does not bundle
`nvngx_dlssnr.dll`: it is NVIDIA's proprietary binary with no redistribution licence. Place
your own copy — the unmodified 310.9.16.0 build from a game you own — in `lib/dlss-nr/` of the
unpacked release, or in `~/.local/share/nativ64/dlss-nr/` (the only place for it with the
AppImage, which is read-only). The runner loads only that known
build (it checks the SHA-256) and refuses any other file. Turn on **Neural rendering** under
Graphics > vkx, or load `vkx 1440p DLSS 5`. The Play page notes when Neural rendering is on
and no file is found. The other DLSS features (SR, FG, ray reconstruction) use the feature
libraries bundled in `lib/dlss/` (from the NVIDIA DLSS SDK), so they work out of the box under
both vkx and larp — no drop-in and no system model folder needed.

## Launcher and in-game controls

The launcher and the game window show version 1.5.5-rc1 in their titles. Load a hardware
preset on Play, or choose each setting yourself in Settings. The Help page opens the local guide.
F9 shows frame rate, frame time, GPU load and memory. F10 opens larp's settings and
releases the mouse. Turn on Cheats in the launcher to add the single-player cheats page.
It offers health, wanted level, weather, clock, money and vehicle controls.

## Tested on

- NVIDIA GeForce RTX 5090 (driver 620.85.02) and AMD Radeon RX 9070 XT (Mesa radv), in one
  machine
- AMD Ryzen 9 9950X3D2, 192 GB of RAM
- CachyOS, KDE Plasma on Wayland

## Requirements

- For the AppImage: nothing beyond the graphics driver and FUSE. For the tarball: glibc 2.44 or
  newer, so a rolling distribution. Building from source has no such limit.
- Your own copy of the title, unpacked: the folder that holds its `MicrosoftGame.config` and
  the executable that file names.
- x86-64 Linux with a Wayland or Xorg session. systemd is used to cap a run's memory.
  The X11 libraries are loaded only when the X11 window is used, so a Wayland-only system
  doesn't need them.
- A Vulkan GPU with current drivers, Shader Model 6.6 mesh shaders, barycentrics and DirectX
  ray tracing (DXR). For diagnostics only, `LARP_ALLOW_NO_RT=1` bypasses the DXR check.
  It does not bypass the mesh shader or barycentrics checks.
- PipeWire or PulseAudio.
- Tarball and source build only: Python 3.11 or newer for the launcher, and PySide6 for its
  window. The command line works without PySide6.
  - Arch/CachyOS: `sudo pacman -S pyside6`
  - Fedora: `sudo dnf install python3-pyside6`
  - Debian/Ubuntu: `sudo apt install python3-pyside6.qtwidgets`
  - Other distributions: `python3 -m pip install --user PySide6`
- 16 GB of graphics memory and 32 GB of RAM or more. See
  [Graphics memory and RAM](#graphics-memory-and-ram).

## Use the release

The AppImage and the tarball hold the same port. The AppImage adds what the tarball leaves to
your system: glibc 2.44, Python with PySide6 and the Qt libraries, and the Vulkan loader (some
distributions ship one too old for the port's Vulkan 1.4 calls). Your graphics driver is still
the system's. The AppImage mounts itself with FUSE when it starts. Without FUSE, start it with
`--appimage-extract-and-run`, which unpacks it to a temporary folder first and is slower.

A tarball built on the tested system needs glibc 2.44 or newer, so it runs only on rolling distributions
such as Arch, CachyOS or openSUSE Tumbleweed. `ldd --version` shows your glibc. On anything
older, use the AppImage or build from source.

Follow the [quick start](#quick-start) to set up the launcher.

Run everything from the unpacked folder. To update, unpack the new tarball next to the old
one, or download the new AppImage. Settings, caches and saves live in your home folder, so the
new version keeps them. `--install-desktop-entry` adds the launcher to your desktop's menu;
from the AppImage the entry starts the AppImage file, so after moving or replacing it, run
`--install-desktop-entry` again from the new one.

`--self-check` reads no game files. It checks that the binaries start, that every library
they need is found, and that the Vulkan loader, a Vulkan driver, display libraries and the launcher
are there. [RELEASE-NOTES.md](RELEASE-NOTES.md) lists what changed and what is known to break.

The tarball carries everything the port needs apart from glibc, the graphics driver and the
Vulkan loader: nativ64-run, vkd3d-proton, dxil-spirv, the DirectX Shader Compiler library and
the C++ runtime it was built with (used only when the system's is older).

## Point it at your game files

Tell the launcher where the game folder is. On **Play**, click **Choose game folder…** and pick
the folder with `MicrosoftGame.config`; the launcher writes `game_dir` to
`~/.config/nativ64-launcher/config.toml` for you and re-checks the files. You can also write that
file by hand:

```toml
game_dir = "/path/to/the/game"   # the folder with MicrosoftGame.config
```

The launcher detects NVIDIA and AMD cards through Linux DRM. The command
`./run.sh --self-check` names them. The launcher's "Graphics card" setting chooses between
them. Leave `card_nvidia` and `card_amd` unset unless you have several cards from the
same vendor. To pick a particular one, give part of its name in the same file:

```toml
card_nvidia = "RTX 4080"
card_amd = "RX 7900"
```

For an AMD card the text must appear both in the Vulkan device name (`vulkaninfo --summary`)
and in the PCI name (`lspci`).

`--game-dir DIR` on the command line overrides `game_dir` for one call.

## Command-line options

```
./run.sh --load-preset "NVIDIA 1080p"   # or "AMD 1080p", or a DLSS or FSR preset
./run.sh --check                       # loads the executable, runs none of it, opens no window
./run.sh --prepare                     # translates the shaders ahead of time (optional)
./run.sh                               # the launcher's window; press Play
```

`./run.sh --play` starts a run without the window. `./run.sh --help` lists every option.

Settings live in `~/.config/nativ64-launcher/`, caches and run logs in
`~/.local/state/nativ64-launcher/`, saves in `~/.local/share/nativ64/`.
`./run.sh --zip-logs` packs the newest run's logs for a bug report, with your user name
masked. [nativ64/docs/launcher.md](nativ64/docs/launcher.md) describes the launcher in full.

## Choosing settings for your hardware

Pick the row for your screen. Each preset selects the named graphics card, opens fullscreen,
reports a Series X console to the game and sets a 60 fps cap. For another card, follow the [card selection instructions](#point-it-at-your-game-files).

| Output | NVIDIA, game upscaler | NVIDIA, DLSS | AMD, game upscaler | AMD, FSR |
| --- | --- | --- | --- | --- |
| 1920x1080 | `NVIDIA 1080p` | `NVIDIA 1080p DLSS` | `AMD 1080p` | `AMD 1080p FSR` |
| 2560x1440 | `NVIDIA 1440p` | `NVIDIA 1440p DLSS` | `AMD 1440p` | `AMD 1440p FSR` |
| 3840x2160 | `NVIDIA 4K` | `NVIDIA 4K DLSS` | `AMD 4K` | `AMD 4K FSR` |

Resolution sets the output size, including the swap chain. Loading a preset starts from the
switch defaults. The plain presets leave Upscaler off, so the game renders at two thirds of
each output dimension and upscales the result on a 16:9 screen.

For full resolution at 1080p or 1440p, set **Render scale (upscaler off)** to **Native
(full resolution)** (`LARP_NATIVE_RENDER=1`) and restart. TAA2 still smooths edges. The
matching profiles are `NVIDIA 1080p native`, `NVIDIA 1440p native`, `AMD 1080p native` and
`AMD 1440p native`.

For an ultrawide screen, set Resolution to 2560x1080, 3440x1440 or 5120x1440. The scene
fills the screen and the HUD stays in a centered 16:9 area at its normal size. Radar
placement **Screen edge** moves the HUD out to the screen edges instead. It is experimental:
now and then a piece of the HUD comes out stretched for a frame.

The DLSS and FSR presets use Native scale at 1080p and Quality at 1440p and 4K. The built-in play
profiles leave NVIDIA Smooth Motion off. You can enable it under Graphics.

### Why there is no 4K native profile

Native rendering above 2560x1440 can smear textures, with or without Smooth Motion.
At 4K the game normally draws 2560x1440 and upscales. Some players still see faint ghosting
at that setting. The cause is unknown. To help track it down, larp logs render targets that
match the lower resolution when native rendering is on. For 4K, try `NVIDIA 4K DLSS` or
`AMD 4K FSR`.

Ultrawide hits the same problem. The game draws ultrawide at full resolution, so 3440x1440
and 5120x1440 go over the limit and smear. 2560x1080 stays under it but hasn't been played
yet. Until this is fixed, ultrawide at 3440x1440 or wider is not recommended.

### Upscalers

Start with the plain preset to use the game's own upscaler. DLSS is experimental and needs
an NVIDIA RTX card; the release bundles the NGX feature libraries in `lib/dlss`, so no system
model folder is needed. The AMD FSR profiles select **FSR 4 (experimental)**. The release includes the sidecar and its model and shader files. If the
sidecar cannot use your GPU or the current frame, larp switches to native FSR 3.1. Look for
`FSR backend:` in the run log. Select **FSR 3.1** to use it directly, including on the
packed RGB9E5 output. Leave sharpening off for FSR 4 (experimental).

An upscaler can cost more GPU time than the game's own pass at the same render scale.
With DLSS or FSR selected, choose MVFG and a multiplier for motion-vector frame generation.
It does not change the simulation rate and is separate from NVIDIA Smooth Motion.

Upscaler render
scale sets the fraction of each output dimension to draw. Larp rounds the result to a
16-pixel grid. Native (1.0) uses DLAA or FSR for anti-aliasing only. The other scales are
Ultra quality (0.77), Quality (0.667), Balanced (0.58), Performance (0.5) and Ultra
performance (0.333).

Frame-rate cap defaults to 30 fps in the game. Play tests used a 60 fps cap. Try 30 or 40
on a slower CPU. The 120 and 240 fps caps also shorten the game clock's smallest step.
Neither has been tried.

The play presets use `no_descriptor_heap` to avoid a path that drew red lines on NVIDIA
and deformed mouths on AMD. They also enable XMA audio, decode Opus on its own thread and honor the game's thread
priorities. Linux chooses which CPUs run the threads. To restore the game's CPU masks, turn on
**Apply the title's thread affinity** (`NATIV64_THREAD_AFFINITY=1`).
The game is told about all of the PC's processors but one, at most 31, the most its processor
mask can take. **Processors the game sees** (`NATIV64_CPU_LIMIT`) sets another count, from 1 to 31.

The Sound and game page has a group of fixes for running above 30 fps and for bugs the
console version also has. Frame-rate fixes (swimming, ropes, the game timer, loading
deadlines), water that steps on the game's 30 Hz tick, GI probe budgets that follow frame
time, a render thread that wakes on the GPU's signal and a skipped per-frame cache flush are
on unless you turn them off. **Game bug fixes** (17 of them: animals, AI stalls, weather, GPS,
turrets) is off in a fresh launcher and on in every play preset. If water ever freezes, turn
off **Water steps at 30 Hz** and tell us where it happened.

| Extra variable in each play preset | What it does |
| --- | --- |
| `LARP_KEEP_ALL=1` | Keeps graphics pipelines in RAM for their first draw to avoid a hitch. This takes about 11 GB. |
| `LARP_NULL_RETURNED_SLOTS=1` | Clears each returned view slot with a matching null descriptor so it no longer points at the old resource. |
| `LARP_HOLD_RELEASED_S=60` | Keeps released game textures for up to 60 seconds so late reads can still see their contents. |
| `LARP_HOLD_HEAPS_S=600` | Keeps empty streamed texture heaps mapped for up to 600 seconds so late reads don't hit unmapped memory. |
| `LARP_HOLD_RELEASED_MB=6144` | Native presets only. Holds up to 6 GB of released textures instead of 2 GB, a test against texture flashing at native 1440p. |
| `LARP_QUAD_VARIANT_STRICT=1` | Skips a draw if its quad mask variant isn't ready rather than drawing it unmasked. |

### Window system

The runner opens a Wayland window when `WAYLAND_DISPLAY` is set and falls back to X11 when
only `DISPLAY` is set, or when the Wayland connection fails. To pick one yourself, set
`NATIV64_WINDOW_BACKEND=wayland` or `x11`. An explicit choice never falls back to the other.
The game has not been tested on a real Xorg session.

### Mouse and keyboard

The desktop pointer disappears over the game window without being captured. Set
`NATIV64_CURSOR=show` to keep it visible.

Turn on **Direct mouse camera** in the launcher (`LARP_MNK=1`). Click the window to capture
the mouse, and press F10 to let it go. Mouse movement turns the camera and picks a slot on
the weapon wheel. Hold Shift while moving to sprint. In a vehicle, the movement keys are gas,
brake and steering. Menus get a pointer: click an item to pick it, scroll to move through a
list. On the pause map, drag to pan and scroll to zoom around the pointer.

Both engines support **Button prompts**. Choose **Keyboard** for the bound keys or
**PlayStation** for PlayStation symbols. Animated prompts keep their original icons.

### Controllers

Click **Detect controllers** in Settings. Pick a pad to save it for Play, or choose
Automatic to clear your choice. If the saved pad is absent, Play tries another matching
pad without erasing your preference. Run `./run.sh --list-pads` to see which backend
found each pad. `--detect-controllers` lists selection keys; `--controller KEY` saves one.
Automatic tries SDL3 or SDL2, then Linux joystick and event devices. If a Steam Controller
moves the desktop pointer, choose a gamepad layout in Steam.

For a DualSense or DualSense Edge, open Settings > Controls. Set **DualSense adaptive
triggers** or **DualSense light bar** to **Game controlled**. Neither is on by default.
They need write access to the selected pad's `hidraw` device. You can also choose a fixed
light bar colour. Game-controlled lighting resets to dim blue on normal exit.

### Import saves from a Wine prefix

Open Saves and scan for upstream larp saves. Start with the known locations; use **Scan
more drives** if the prefix lives on another mount. The importer converts the last
complete version or an older loose save into a native container. Check the destination
and preview the import before allowing replacement. The launcher backs up the native saves;
use Restore on the Saves page if you need the earlier copy.

```
./run.sh --import-saves                  # list candidates
./run.sh --import-saves --scan-deep      # include mounted drives
./run.sh --import-saves /path/to/source --dry-run
```

### Graphics memory and RAM

These numbers are peaks from play runs on the two tested cards. Larp keeps texture memory up
to a target just under the driver's budget, so the amount it uses grows with the card.

| Card memory | What the runs used | Advice |
| --- | --- | --- |
| 32 GB (RTX 5090) | 13 to 17.5 GB at 1080p, 1440p and 4K | Any preset |
| 16 GB (RX 9070 XT) | 14.8 GB at 1440p with or without FSR | 1080p or 1440p, or 4K with FSR or DLSS |
| 16 GB (RX 9070 XT) | 14.5 GB at 4K without FSR, at the card's limit | Avoid `AMD 4K` on a 16 GB card |
| Less than 16 GB | Not tested | Start with a 1080p preset |

When the card runs short, larp drops the holds that protect textures the game has released
but may still read. On a 16 GB AMD card, use
`AMD 4K FSR` or a 1440p preset instead of `AMD 4K`.

With the presets' `LARP_KEEP_ALL=1`, the game process used 13 to 22 GB of RAM in most runs
and up to 31 GB in long ones. `NATIV64_MEMORY_MAX` caps a run at 48 GB by default.

- 64 GB of RAM: use the presets as they are.
- 32 GB: remove `LARP_KEEP_ALL=1` from Extra variables. That saves about 11 GB. Expect more
  hitches the first time the game uses a pipeline. Not tested.
- Less than 32 GB: not tested.

### Optional pipeline settings

1.1.0 adds three switches from upstream larp. All are off unless you add them to Extra variables.

| Variable | What it does |
| --- | --- |
| `LARP_PIPELINE_WAIT_MS=8 LARP_PIPELINE_WAIT_MULTI_DROP=1` | When a mesh draw's pipeline isn't ready, skip the draw instead of waiting, again on later frames until the pipeline is ready. This cuts the long driving hitches but some geometry can be missing for a few frames. |
| `LARP_WARM_MANIFEST=on` | Remembers which pipelines the driver already has cached, so later starts skip building them again. `verify` builds them anyway and checks the record. The record is tied to the exact vkd3d-proton build and driver version. |
| `LARP_PIPELINE_WORKER_BOOST=1` | Raises a pipeline worker's priority while the game waits on it. It doesn't lower it again when the job ends. |

None of these has been tried in play yet.

Extra variables override the dropdowns. If a saved preset has `LARP_FRAME_RATE=60` on its
extra line, remove it before changing the cap.

A cold start can take about 12 minutes. On the tested machine, Prepare translated the shaders
in about 63 seconds on 32 threads. The driver still builds pipelines on the first run. The
game accepts input once they're ready. Later runs reuse the cached shaders and pipelines.

## Reporting a problem

On **Play**, load `vkx diagnostics` for vkx, or `NVIDIA diagnostics` or `AMD diagnostics` for
larp. Try to reproduce the problem. The vkx profile turns on memory checks, resource history, checkpoints and full
breadcrumbs. It shows frame timing and writes thread stacks if the game stops responding. These
checks slow the game down. The larp profiles use `prefix-diag2` for more detailed logs.

Send the run's `title.log` or use `./run.sh --zip-logs` to pack the logs without saves or
screenshots. Load your play profile again afterwards.

## Known issues

- **Black menus or missing graphics on some RTX 30/40 cards.** The compatibility profile is
  experimental. If it doesn't help, select **larp** on Play. See [Two engines](#two-engines).
- **ReBAR placement failed at startup.** We reproduced this on an RTX 4090 with driver 595.84
  before the first frame. Graphics state refresh cannot fix this startup error. Use larp.
- FSR 4 (experimental) builds its fixed model pipelines during loading instead of on the
  first upscaled frame. Occasional hitches remain. Select FSR 3.1 to skip the sidecar.
- The X11 backend has not had a game run on real Xorg. On a Wayland session, remove an
  explicit `NATIV64_WINDOW_BACKEND=x11` to let the runner try Wayland first.
- Screen-edge HUD placement can stretch some elements. Switch back to the centered layout.
- Native render scale smears textures above a 2560x1440 render: 4K native and ultrawide at
  3440x1440 or wider. See [Why there is no 4K native profile](#why-there-is-no-4k-native-profile).
- The shader cache key changed. Run Prepare or let the first start rebuild the cache.

- Driving can hitch for up to about a second. In the logged runs the longest hitches were the
  game waiting for a pipeline that another thread was still building. Some hitches remain
  when the title meets a pipeline for the first time. `LARP_PIPELINE_WAIT_MULTI_DROP` (see
  [Optional pipeline settings](#optional-pipeline-settings)) trades those waits for missing
  geometry.
- `AMD 4K` (4K without FSR) runs the 16 GB RX 9070 XT out of graphics memory. Use
  `AMD 4K FSR`, `AMD 1440p` or `AMD 1440p FSR` on 16 GB cards.
- Only the two cards listed under [Tested on](#tested-on) have been tried. Other cards,
  smaller amounts of RAM and other distributions may have problems.

## Build from source

`./build.sh check` lists any missing tool with its package name on Arch, Fedora and
Debian/Ubuntu. You need Rust (rustup, or Rust 1.88 or newer from your distribution), a C and
C++ compiler, meson, ninja, cmake, glslang, `widl` (Arch: `wine`, Fedora: `wine-devel`,
Debian/Ubuntu: `wine64-tools`), Vulkan and zlib development headers, git, curl, Python 3.11 and binutils.
For the vkx renderer you also need clang, glslc, and the SDL3, libzstd and liburing development
packages.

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
   `patches/vkd3d-proton/` and builds `prefix-player` for play and `prefix-diag2` for diagnostics.
   Use `--vkd3d all` for the other builds the launcher offers;
4. builds dxil-spirv from vkd3d-proton's submodule;
5. fetches larp's replacement shaders (HLSL) from upstream larp at a pinned commit and checks
   them against the pinned git tree id;
6. downloads the DirectX Shader Compiler release v1.9.2609 (checksum pinned), which compiles
   those shaders;
7. reads the Linux NGX headers and static library from [NVIDIA/DLSS](https://github.com/NVIDIA/DLSS)
   at v310.9.16, and the FSR 3.1.6 sources from [FidelityFX SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK)
   at v2.4.0. It checks both tag commits. DXC compiles the FSR shader permutations;
8. builds the vkx renderer (`libvkx.a` from `vkx-native/` with clang, NGX from the DLSS SDK);
9. builds `nativ64-run` with larp and vkx, and a second one with larp's
   diagnostics (`--no-diagnostics` skips it);
10. builds the FSR 4 (experimental) sidecar with CMake and runs its CPU tests;
11. stages everything with the launcher in `build/stage`, laid out as the release.

Options and variables: `./build.sh --help`. `JOBS=8` limits parallel jobs,
`CARGO_TARGET_DIR` moves cargo's output, `VKD3D_SRC` uses a local vkd3d-proton clone,
`LARP_SRC` a local larp clone and `DXC` an existing Linux dxc.
Set `LARP_DLSS_SDK` to a DLSS checkout
and `LARP_FSR_SDK` to `Kits/FidelityFX` in a FidelityFX checkout to build without fetching either SDK.
The build bundles the DLSS feature libraries (SR/FG/RR) from the DLSS SDK into `lib/dlss`. DLSS 5's
`nvngx_dlssnr.dll` is a user drop-in and is never staged. The build never downloads or reads game files.

The public source does not generate the FSR 4 (experimental) shader and model binaries.
Unpack this version's release and set `LARP_FSR4_ASSETS` to the absolute path of its
`lib/fsr4/assets` directory before running `./build.sh`. The build verifies those files and
stages them beside the sidecar. Without them the source build still supports FSR 3.1.
Packaging requires the complete runtime set, not the SDK DLL or the extraction workspace.

The custom shader pack is a build input too. Set `NATIV64_VKX_SHADERS` to a folder of the
donated renderer's built shaders (`<hash>.spv` and `.desc`) to stage them in `lib/vkx-shaders/`.
Without it the release still runs vkx, which translates every program itself. The public source
does not hold the pack. The DLSS 5 neural rendering DLL is never staged: it is a user drop-in
(see [DLSS 5 neural rendering](#dlss-5-neural-rendering-drop-in)), and `package.sh` refuses it.

`./package.sh` makes the release tarball in `dist/` from `build/stage`. It bundles the
libraries the binaries need that are not part of glibc, the graphics driver or the Vulkan
loader, and it refuses to package a file that holds a path of the build machine.

`./appimage.sh` then makes the AppImage in `dist/` from the tree `package.sh` left in
`build/package`. It copies the build machine's glibc, Python with PySide6, the Qt libraries and
plugins the launcher uses, and the Vulkan loader into the image. It needs `mksquashfs`
(squashfs-tools) and Python with PySide6, and it downloads the AppImage runtime
([type2-runtime](https://github.com/AppImage/type2-runtime)) at a pinned checksum, or takes it
from `APPIMAGE_RUNTIME`.

## Repository layout

| Folder | What it is |
| --- | --- |
| `nativ64/` | The loader, the system services (`crates/nativ64`, `nativ64-gpu`, `nativ64-loader`), the glue to larp (`crates/nativ64-larp`) and to vkx (`crates/nativ64-vkx`), and the launcher |
| `vkx-native/` | The donated direct-Vulkan renderer (vkx), built into `libvkx.a` by its own CMake |
| `larp-native/` | The larp crates nativ64 builds, ported to Linux. larp's replacement shaders are fetched by `build.sh` |
| `native-d3d12/` | `dxgi-wayland` (DXGI on Wayland or X11) and the patches to the `windows` crates |
| `patches/vkd3d-proton/` | Our vkd3d-proton patches: `diag2` (diagnostics and pipeline statistics), `scratch-counts`, `bigheap` |
| `fsr4-sidecar/` | Vulkan provider source for FSR 4 (experimental) |
| `scripts/run-title.sh` | Starts `nativ64-run` on the title; the launcher calls it |
| `build.sh`, `package.sh`, `run.sh`, `packaging/` | Build, release and run scripts |

## Licences

Larp and the code copied from it use GPL-3.0-or-later. Other components keep their own
licences. NGX is proprietary. The vkx renderer is donated code and the DLSS 5 neural rendering
DLL is NVIDIA's, never bundled. See [LICENSES.md](LICENSES.md) before distributing a binary.

## Credits

- [Ybucaille/nativ64](https://github.com/Ybucaille/nativ64), where the loader and system
  services started.
- [VIctory](https://github.com/Marvisak/VIctory) and its forks, and
  [larp](https://github.com/gamingwithhomie/larp) with its contributors and its AMD fork. The
  renderer is their work, ported to Linux.
- The author of the shared C++ port, who donated the vkx renderer and its built shaders. vkx
  adapts their renderer, translator and host core; the custom shader pack is their work.
- [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton) and
  [dxil-spirv](https://github.com/HansKristian-Work/dxil-spirv).
- Microsoft's [DirectX Shader Compiler](https://github.com/microsoft/DirectXShaderCompiler) and
  AMD's [D3D12 Memory Allocator](https://github.com/GPUOpen-LibrariesAndSDKs/D3D12MemoryAllocator).
