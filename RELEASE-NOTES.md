# Release notes

## 1.1.0

This release takes fixes and pipeline changes from upstream larp. It passed the unit and GPU
tests but hasn't been played yet. If it misbehaves, go back to 1.0.0.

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
