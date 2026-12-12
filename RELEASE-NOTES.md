# Release notes

## 1.5.5-rc1

This is a test build. The launcher now selects vkx on all detected NVIDIA cards unless you
already picked an engine. Other systems default to larp. You can change engines on Play.

- **Square shadows:** Auto turns compute batching off for Translated shaders. With Custom
  shaders, try **Compute batching > Disabled** or load **vkx Square shadows (disable batching)**.
  This profile keeps your other choices. Compare the same scene after restarting.
- **Black menus:** Try **vkx RTX 30/40 Compatibility (experimental)**. It uses 1080p SDR,
  refreshes graphics state and checks indirect work counts. We have not verified it on a 4090.
  If vkx won't start or the picture stays black, switch to larp.
- **Diagnostics:** The vkx diagnostics profile now records resource history and checkpoints.
  These checks can affect timing. Switch back to a normal play profile afterwards.
- **Smooth Motion:** Built-in play profiles leave it off. Saved settings keep your choice.
- **larp:** Fixed streaming memory accounting and unnecessary GPU startup on CPU-only fence
  waits. Limited queued pipeline writes by size and reduced repeated work during texture streaming.

## 1.5.4

- Fixed a vkx startup allocation failure reported in #9 on an RTX 5070 Ti with 16 GB of system
  RAM. vkx now sizes the streaming pool to fit the game's memory budget, even when the graphics
  card has room for a larger pool. No settings change is needed.
- The allocation that failed in #9 now passes in a test using the reported memory limits. We
  still recommend 32 GB of system RAM for gameplay.
- Fixed **Prepare** on NVIDIA laptops where **Play** found the GPU but larp could not match its
  name in the PCI database. If you added `NATIV64_GPU="RTX 4070"` to **Extra variables** for
  this problem, you can remove it.

The reporter for #4 confirmed that 1.5.3 restored the full Settings menu on an RTX 5080.
The RTX 30- and 40-series black screen in #6 is separate. Use **larp** if you encounter it.

## 1.5.3

- Both engines can show PlayStation button prompts. Under **Settings > Controls**, you can also
  let the game control the adaptive triggers and light bar on a DualSense or DualSense Edge.
  Each option is independent and off by default. The effects need write access to the selected
  controller's `hidraw` device. Thanks to deadkid15 for the controller changes in PR #5.
- On GPUs that support native A8 render targets, vkx now writes alpha correctly when drawing
  the Settings menu. This addresses missing menu content reported in #4.
- vkx now releases pending swapchain images before requesting another one when the window is
  hidden. This fixes a timeout when minimizing or hiding the window. The log now records window
  state, skipped frames and a brightness sample to help diagnose black screens.
- Both engines now handle a startup crash on CPUs that cannot execute the game's `CLWB`
  cache write-back instructions.

### Still open

- The fullscreen black screen and native 4K ghosting in #3 are still under investigation.
  For ghosting above 2560x1440, try a 4K DLSS or FSR preset instead of native rendering.
  The larp log now identifies render targets that still use a lower resolution.
- For a black screen with vkx on RTX 30- or 40-series cards, select **larp** on Play.
  This release does not fix #6.

## 1.5.2

- **Engine selection.** The launcher now defaults to vkx only on detected GeForce RTX 50-series
  cards. Other cards and unknown models start on larp. Saved choices still win. If you chose vkx
  on an RTX 30 or 40 and see a black screen, switch to larp on Play. This release changes the
  default, not the underlying rendering problem.
- **vkx diagnostics.** Load this profile to record individual GPU operations, check GPU memory,
  show frame timing and collect thread stacks on a hang. Switch back to a play profile afterwards.
- **4K interface, PR #7.** At other output sizes, vkx scales the menus and HUD from a separate
  3840x2160 image. Turn off **4K interface** in Graphics to restore the previous behaviour.
- **Wayland HDR, PR #8.** With HDR set to On, vkx prefers a native Wayland window on Wayland
  desktops. Auto and Off keep SDL's default. Thanks to craftycorvid for both changes.
- **Linux packages.** The AppImage includes glibc, Python, PySide6 and the Vulkan loader.
  The tarball now bundles generic x86-64 runtime libraries. The runner no longer needs
  libcrypto for hashing. Source builds no longer require libblake3 or SPIRV-Tools for vkx.
- This build runs the base game only. It does not install or read offline add-on IDs.

## 1.5.1

- **Game-folder picker.** Play gains a **Choose game folder…** button: pick the folder with
  `MicrosoftGame.config` and the launcher writes `game_dir` to `config.toml` for you and
  re-checks the files. No hand-editing needed for first run.
- **DLSS works out of the box.** The release now bundles the DLSS feature libraries (SR, FG,
  ray reconstruction) from the NVIDIA DLSS SDK in `lib/dlss/`, and the launcher points
  `LARP_DLSS_PATH` there for both vkx and larp. No system model folder is needed (the Linux
  driver installs none). DLSS 5 neural rendering (`nvngx_dlssnr.dll`) is still a user drop-in —
  it is NVIDIA's proprietary binary with no redistribution licence.

### Known issues

- **vkx gives a black screen on NVIDIA RTX 30- and 40-series cards.** Only the RTX 5090
  (50-series) has been played. On a 30- or 40-series card, choose **larp** on Play until this
  is fixed.

## 1.5.0

This release adds a second renderer, **vkx**, and makes it the default on NVIDIA cards. larp
(the D3D12-over-vkd3d renderer) stays the default on AMD and the fallback everywhere. Pick the
engine on **Play**; every choice is saved. A launcher upgraded from before 1.5.0 on an NVIDIA
card moves to vkx on its own.

### The vkx renderer

- vkx is a direct-Vulkan renderer adapted from a C++ port its author donated. It runs the
  title's console D3D12 without vkd3d-proton. It needs an NVIDIA card; the launcher offers it
  only when a vkx-capable runner and an NVIDIA card are present, and falls back to larp
  otherwise.
- Built-in vkx profiles: `vkx 1440p DLSS` (the first entry, full play settings), `vkx 1080p
  DLSS` (DLAA), `vkx 4K DLSS` (Performance), `vkx 1440p DLSS 5` and `vkx diagnostics`. The
  DLSS profiles use ray reconstruction with the pre-transparency picture and a 60 fps cap.
- **Custom shaders** ship in `lib/vkx-shaders/`: the donated renderer's built shader pack.
  **Settings > Graphics > vkx > Shaders** is **Custom** by default; **Translated** makes vkx
  translate every program itself. The custom set draws the car glass and the rest correctly.
- **Prepare** under vkx prebuilds the pipeline cache ahead of play. The first start is still
  slow while pipelines compile; a shader-building indicator shows progress, and F9 steps the
  performance overlay (off, fps, frame, full).
- New under vkx: **HDR** (Auto/On/Off) on Graphics, and the **Screen** connector choice on
  Display now applies to both engines. The window's close button ends the game.

### DLSS 5 neural rendering (drop-in)

vkx can use NVIDIA's DLSS 5 neural rendering library (`nvngx_dlssnr.dll`). The release does
**not** bundle it: it is NVIDIA's proprietary binary with no redistribution licence. To use
it, place your own copy — the unmodified 310.9.16.0 build from a game you own — in
`lib/dlss-nr/` of the unpacked release, or in `~/.local/share/nativ64/dlss-nr/`. The runner
loads only that known build (it checks the SHA-256) and refuses any other file. Turn on
**Neural rendering** under Graphics > vkx, or load `vkx 1440p DLSS 5`. Without the file the
launcher says so and the other DLSS features still work.

### Launcher

The launcher opens on **Play** with file, card, shader and controller readiness as flat
coloured labels plus the last run's summary. Settings are sidebar pages (Graphics, Display,
Controls, Sound and game, Profiles, Advanced, Developer); Prepare, History and Saves are under
Advanced. There is no developer flag any more: the developer options are always shown.
`--developer` is accepted and ignored so older desktop entries still start.

### Known issues

- **vkx gives a black screen on NVIDIA RTX 30- and 40-series cards.** Only the RTX 5090
  (50-series) has been played. On a 30- or 40-series card, choose **larp** on Play until this
  is fixed.
- vkx frame generation does not generate frames yet (the log shows `fg_frames generated=0`).
  Leave it off; the DLSS profiles do not enable it.
- A cold vkx start compiles pipelines for several minutes before the title accepts input.
  Prepare ahead of time, or let the first start build the cache.
- AMD cards use larp.
- Everything under 1.3.5 still applies to larp.

## 1.3.5

- The desktop pointer hides over the game window without locking the mouse. Set
  `NATIV64_CURSOR=show` to keep it visible.
- With Upscaler off, choose **Native (full resolution)** under **Render scale (upscaler off)**
  or load a profile ending in `native`. This sets `LARP_NATIVE_RENDER=1`. At 4K it draws
  3840x2160 instead of 2560x1440 and keeps TAA2 for anti-aliasing. Restart after changing it.
- Play profiles leave diagnostics off and load `prefix-player`, the vkd3d-proton build
  without trace logging or assertions. For crash or freeze reports, load `NVIDIA diagnostics`
  or `AMD diagnostics`. Both use `prefix-diag2`. See [Reporting a problem](README.md#reporting-a-problem).
- Linux now chooses which CPUs run the game's threads. Turn on **Apply the title's thread affinity**
  or set `NATIV64_THREAD_AFFINITY=1` to use the game's CPU masks again. Thread priorities do not change.

### Known issue

The launcher starts on NVIDIA, even on an AMD-only machine. It does not switch on its own.
On Settings, set **Graphics card** to **AMD** before you press Prepare or Play.

## 1.3.0

The AMD FSR profiles now select FSR 4 (experimental). This release also adds mouse
controls, ultrawide output, an X11 window and a save importer. Both the launcher and
the game window show the version in the title bar.

### Input

- Turn on Direct mouse camera and click the game window to capture the pointer. Move the
  mouse to look around or select a weapon-wheel slot. The right stick still works. F10
  releases capture. Hold Shift while moving to sprint; in a vehicle the movement keys
  steer, accelerate and brake.
- Click menu entries, scroll through lists, and drag the pause map to pan. The wheel zooms
  around the pointer. Button prompts > Keyboard shows bound keys on static icons;
  animated prompts keep their controller icons.
- Detect controllers lists pads by name and backend. Save a choice for Play or leave it
  on Automatic. A missing pad no longer requires a settings change. `./run.sh --list-pads`
  lists the devices and explains which ones the backend would pick or skip.

### Displays

- Choose 2560x1080, 3440x1440 or 5120x1440 for a wide scene with a centered 16:9 HUD.
  Screen edges moves HUD elements outward instead. The centered layout stays the default.
- With both displays available the runner tries Wayland first, then X11 if the connection
  fails. `NATIV64_WINDOW_BACKEND=wayland` or `x11` selects one without fallback. A
  Wayland session does not need X11 libraries to start the runner.

### Save import

The launcher's Saves page finds upstream larp saves in Wine prefixes and converts them
without starting the game. It reads versioned containers and older loose saves, previews
the destination and backs up native saves before replacing them. Restore can put a backup
back. Use Scan more drives or `--import-saves --scan-deep` for prefixes on another mount.

### Rendering

- FSR 4 (experimental) ships with a Vulkan sidecar, FP8 and INT8 weights, and shaders.
  It uses the game's color, depth and motion views, cropping oversized images and
  converting formats when needed. It chooses a model for the enabled GPU features.
  If the sidecar cannot start or record a frame, larp resets the frame and uses native
  FSR 3.1. The model pipelines build while the game loads, so the first upscaled frame no longer
  waits for that compilation. The log names the active backend and reports slow recordings.
- FSR 3.1 is a separate, non-experimental choice. It writes the game's packed RGB9E5
  output through a temporary target rather than handing scaling back to the game. Motion-
  vector frame generation can use that output. After native upscaling, larp tells
  vkd3d-proton to bind its descriptors again for the next draw.
- Recorded draws, copies and frame generation keep their source images and buffers alive
  until the GPU finishes with them. Reusing a guest address no longer makes a recorded
  copy read the replacement allocation. A failed fence wait does not count as completion.
- Upstream larp changes correct tiled shadows on wave32 hardware, group small mip levels
  at their tile origin, and let queued graphics work proceed around shaders still compiling.
  Slow-frame logs also identify time spent submitting synchronous saves.
  The shader cache key changed. Run Prepare or let the first start translate shaders again.

### Known issues

- FSR 4 (experimental) can still hitch occasionally. A change of active render
  size can switch the backend to FSR 3.1. Choose FSR 3.1 directly to skip the sidecar.
- The X11 backend has not been tested with the game on a real Xorg session.
- Screen-edge HUD placement can stretch individual elements. Use the centered layout instead.
- The earlier limits still apply: cold pipeline builds delay input, driving can hitch, and
  plain 4K can exhaust graphics memory on a 16 GB AMD card. See the README for settings.

## 1.1.0

This release takes fixes and pipeline changes from upstream larp.

### Changes from upstream larp

- Three of larp's replacement shaders now guard against zero, infinite and NaN values
  (upstream larp PR #1418). Bad values there can spread into bloom and wash the screen out
  with light, which happened once in a 1.0.0 run. Whether this fixes that run's blowout is
  not known yet.
- Root signatures are reused per device instead of being created for every pipeline.
- The pipeline catalog reuses the index it read at startup, and checks each saved shader's
  stage before replaying it. One damaged line in the quad pipeline list no longer stops the
  rest of the catalog from saving.
- Fixed a hang where a draw could wait forever for a pipeline that startup warming skipped,
  when no pipeline worker thread was running.
- The count of pipelines created during play now includes ones a worker built while the game
  waited. The old count showed 0 during the worst driving hitches.

### New switches, off by default

- `LARP_PIPELINE_WAIT_MS=8 LARP_PIPELINE_WAIT_MULTI_DROP=1` skips mesh draws whose pipeline
  isn't ready, on every frame until it is, instead of waiting. Expect missing geometry for a
  few frames in exchange for shorter hitches.
- `LARP_WARM_MANIFEST=on` (or `verify`) lets later starts skip building pipelines the driver
  already has cached. The record is tied to the loaded vkd3d-proton build and driver version.
- `LARP_PIPELINE_WORKER_BOOST=1` raises a pipeline worker's priority while the game waits on
  it, and doesn't lower it again afterwards.

### Known issues

- Driving can hitch for up to about a second. The worst hitches were waits for pipelines
  another thread was building.
- Everything listed under 1.0.0 still applies.

## 1.0.0

Larp is the only renderer. The tarball needs glibc 2.44 or newer, so it runs
on rolling distributions only (Arch, CachyOS, openSUSE Tumbleweed and the like). On other
distributions, build from source. You need your own copy of the game files.

### Launcher and rendering

The launcher has a Help tab, a `diagnostics` profile and twelve fullscreen play presets.
The plain presets leave Upscaler off. The game renders at two thirds of each output
dimension and upscales the picture itself.

| NVIDIA, game upscaler | NVIDIA, DLSS | AMD, game upscaler | AMD, FSR |
| --- | --- | --- | --- |
| `NVIDIA 1080p` | `NVIDIA 1080p DLSS` | `AMD 1080p` | `AMD 1080p FSR` |
| `NVIDIA 1440p` | `NVIDIA 1440p DLSS` | `AMD 1440p` | `AMD 1440p FSR` |
| `NVIDIA 4K` | `NVIDIA 4K DLSS` | `AMD 4K` | `AMD 4K FSR` |

Frame-rate cap offers 30, 40, 60, 120 and
240 fps. All play presets use 60.

Resolution now sets the swap chain size as well as the scene output. Upscaler offers Off
(the game's own upscaler), DLSS through NGX on NVIDIA RTX cards, or FidelityFX FSR 3.1.6
on any vendor's card. Both native upscalers are experimental and can run slower than the
game's own upscaler, which renders at the same two thirds of each dimension as the Quality
presets. On the RTX 5090, 4K with the game's upscaler ran faster than 4K with DLSS Quality.
Start with the plain presets.
With either one, select MVFG and a multiplier to generate frames from the game's motion vectors.

### Changes from upstream larp

- Shader translation used 27% less CPU time for wave32 and 34% less for wave64. Prepare
  rebuilt the shader cache in about 63 seconds on 32 threads. The translation cache key
  changed, so existing shaders need translating once more.
- Reverb now uses a real FFT and runs about four times as fast per audio block.
- Larp reads settings files marked as UTF-16 and keeps readable settings when a file has
  damaged text. A warning gives the line number. If the game overwrites an explicit Object
  detail (LOD) setting, larp restores it.
- At startup, larp refuses a GPU that reports no Shader Model 6.6 mesh shaders or no
  barycentrics. It also refuses DXR tier 0. For diagnostics only, `LARP_ALLOW_NO_RT=1`
  bypasses the DXR refusal, not the other two checks.
- The renderer makes fewer CPU-side allocations and copies. It reuses scratch buffers for
  texture uploads and reads pipeline catalog entries without copying them.

### What works

- Frame rates from the most recent play runs:

  | Card | Output | Upscaler | Median fps in the world |
  | --- | --- | --- | --- |
  | RTX 5090 | 1920x1080 | the game's | 44 and 55 (two runs) |
  | RTX 5090 | 2560x1440 | DLSS at 0.58 scale | 49 |
  | RTX 5090 | 3840x2160 | DLSS Quality | 31 |
  | RX 9070 XT | 2560x1440 | the game's | 51 |
  | RX 9070 XT | 2560x1440 | FSR Quality | 50 |
  | RX 9070 XT | 3840x2160 | the game's | 40 |

  Each figure is the median of larp's 5-second frame-rate samples once the world was drawing,
  with a 60 fps cap. The RTX 5090 runs at 1080p and 1440p used the build from just before this release.
- larp's performance panel shows frame rate, frame times, lows, GPU load and memory. The
  built-in profiles leave it off. Press F9 to show it.
- F10 opens larp's settings menu. The launcher's "Cheats" setting adds a page of
  single-player cheats there. It is off by default.
- On NVIDIA, the driver's Smooth Motion frame generation works and the NVIDIA presets enable it.

### Known issues

- A cold start can take about 12 minutes while the pipelines are built, and the title takes
  no input until they are. Later starts are shorter. The launcher's Prepare translates the
  shaders ahead of time.
- Some hitches remain when the title meets a pipeline for the first time.
- Keeping every pipeline in memory costs about 11 GB of RAM.
- `AMD 4K` (4K without FSR) runs the 16 GB RX 9070 XT out of graphics memory. Use FSR or
  1440p on 16 GB AMD cards. The README lists memory advice for each setting.
- Only the two cards above have been tried.
