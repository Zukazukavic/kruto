# Launcher

The launcher is a small window for picking the title's settings and starting a play run,
so you do not have to change a setting in game and restart. It runs vkx or larp.

## Starting it

```
nativ64/launcher/nativ64-launcher
```

It needs Python 3.11 or later and PySide6 (Qt 6). It takes the folder that holds the
`nativ64` checkout as the game folder. To use another folder, pass
`--game-dir DIR`, or write it in `~/.config/nativ64-launcher/config.toml`:

```toml
game_dir = "/games/title"
# vkd3d_root = "~/.local/state/nativ64-launcher/vkd3d-native"
# card_nvidia = "RTX 5090"    # part of each card's name (see "Graphics card")
# card_amd = "RX 9070"
# card_amd_pci = "0000:05:00.0"  # the AMD card's address, if the launcher does not find it
```

To add it to the desktop menu, run it once with `--install-desktop-entry`. That writes
`nativ64-launcher.desktop` into `~/.local/share/applications` (or
`$XDG_DATA_HOME/applications`). In a packaged installation, use
`./run.sh --install-desktop-entry` so the shortcut can use the same startup script.

The launcher and game windows both show `nativ64 launcher 1.5.5-rc1`. To rename only the game
window, set `NATIV64_WINDOW_TITLE="My window"` under "Extra variables".

The window has a sidebar on the left. Under Game are Play and Settings. Under
Maintenance are Prepare, History, Saves, and Files when a checksum list is installed.
Help, under About, shows the launcher version, licences and project link. The header
shows the page name and a pill with the run state: Stopped, Running, or Preparing.

The same actions work without the window:

| Option | What it does |
| --- | --- |
| `--version` | Prints the launcher name and version |
| `--print-env` | Prints the environment the next run gets (`-u VAR` lines are unset) |
| `--play` | Starts a run with the current settings and prints its folder |
| `--prepare` | Runs a prepare with the current settings, prints its lines and returns its exit code |
| `--stop` | Sends SIGTERM to a prepare if one is up, else to the title of the run the launcher started (`--stop --kill`: SIGKILL) |
| `--history` | Lists past runs |
| `--zip-logs [RUN]` | Zips the logs of the newest run, or of the run folder you name, and `settings.json` into `<run>-logs.zip` in the state folder. Your home folder becomes `~` and your user name `user`. Pictures and saves stay out. It lists each file it added |
| `--list-pads` | Lists input devices and shows which controller matches the current settings |
| `--check` | Runs `run-native.sh --check`, the import check, with the larp binary. It opens no window |
| `--card nvidia\|amd` | Saves the card for runs and prepares |
| `--presets` | Lists the presets, yours and the built-in profiles. Each built-in is marked, with whether it has been played |
| `--load-preset NAME` | Loads a preset or built-in profile, as "Load" does. Quote names with spaces, e.g. `--load-preset "AMD diagnostics"` |

## Settings page

Settings has seven sub-pages, picked from the row of buttons at the top: Graphics,
Display, Controls, Sound and game, Profiles, Advanced and Developer. Graphics shows the DLSS, FSR and ultrawide sections when they apply.
Each list marks its default with "(default)". Settings marked "experiment" have not been tried in the world yet, or are
being measured one run at a time. You can also type into "Screen" the connector name of a
screen. The launcher saves it when you press Enter or leave the box.

The launcher saves changes in `~/.config/nativ64-launcher/settings.json`. On first use it
imports known keys from the state folder's `victory-settings.txt` and renames the original to
`victory-settings.txt.imported`. Unknown lines stay in that archive. DSP now uses
`LARP_DSP_GAIN` and `LARP_DSP_CONVOLVE`; refresh checking uses `NATIV64_REFRESH_CHECK`.
The Win32 library overrides are `LARP_DXGI_LIBRARY` and `LARP_DXCOMPILER`.

Play opens first. Its top card holds **Play** and **Stop**. Below it come the profile
row and "Ready to play?", one line each for game files, graphics card, shaders and
controller. **Shader details** goes to Prepare. Under vkx the shaders line also says how
much its pipeline cache holds. The red card under them is for bug
reports. **Zip logs for a report** does what `--zip-logs` does for the latest run and
shows where it put the zip. Settings > Advanced also has the experimental ReBAR upload
switch. Leave it off unless you're testing.

"Extra variables" takes any `VAR=value` words, and `-u VAR` to unset one. The launcher applies
them last. It always unsets `NATIV64_INPUT_SCRIPT` and `NATIV64_INPUT_SOCKET`, so a run
takes manual input only.

Settings > Advanced lists what the next run will do differently from the defaults, and
where each difference comes from. "Back to defaults" on Profiles resets every setting the launcher
knows and empties the extra line.

Presets save the current settings under a name. "Load" puts them back. "Delete" removes
the preset. The launcher keeps presets in `~/.config/nativ64-launcher/presets.json`. The
list also holds the built-in profiles (see "Built-in profiles").

To add a setting, add one `[[switch]]` entry to `launcher/nativ64_launcher/switches.toml`
and record its reader in [the settings index](setting-readers.tsv). The index also covers
the launcher and runner CLI, runtime variables read by the host crates, and the settings
passed to larp in the built-in profiles. External source locations use `larp-native` at `a2c29b2d` and vkd3d-proton at `71cae09`.

## Mouse camera and prompts

Turn on **Direct mouse camera** to add captured mouse movement to camera look.
The controller's right stick still works. **Use larp setting** leaves `LARP_MNK` unchanged.
**On** sets it to `1`. **Off** sets it to `0` and overrides the saved setting. Restart
after changing it. F10 releases the mouse. Click to capture it again.

The same switch gives menus and the pause map a pointer. Click a menu item to pick it and
scroll to move through a list. On the map, drag to pan and scroll to zoom around the
pointer. On wide output only the centered 16:9 area takes clicks; the side bands ignore them.

With the default direct bindings, hold Shift and move to sprint. In a bindings file,
`Sprint` names the key. `SprintMode` takes `TapA`, `HoldA`, `Click` or `HoldLs`.
See [Direct mouse and keyboard prompts](library.md#direct-mouse-and-keyboard-prompts)
for the button each mode sends. A PC bindings file still takes precedence.

Under **Button prompts**, choose **Keyboard** for the keys bound at startup or **PlayStation**
for PlayStation symbols. **Stock** keeps the Xbox icons. Both engines use this setting for
static icons only. Switching controllers does not change the icons.

## Controllers

On a DualSense or DualSense Edge, set **DualSense adaptive triggers** or **DualSense light bar**
to **Game controlled** in Settings > Controls. Both are optional. By default the triggers stay
plain and the launcher leaves the light bar alone. A fixed colour overrides game colours.
Game-controlled lighting resets to dim blue on a normal exit.

These options need write access to the selected pad's `hidraw` device. They work independently
of **Gamepad rumble** and **Button prompts**.

Click **Detect controllers** on Play or under Settings > Controls. The list shows each
pad's name, vendor and product IDs, and input backend. It marks the pad Automatic would try first. Choose a pad to save it for Play.
If that pad is asleep or unplugged, Play tries other pads that match your filters. It keeps your
saved choice. Choose Automatic to clear it.

**Show all devices** lists alternate backends and devices that Automatic skips. You can select a
flight stick marked `explicit-only`. A keyboard with no pad mapping is for diagnostics only.
You cannot select it or a device that shares its saved key with another row. Keyboard and mouse
controls still work without selecting a pad.

From the launcher CLI, `--detect-controllers` prints the same choices and their keys. Add
`--show-all-devices` for the full list. Use `--controller 'KEY'` to save a choice or
`--controller auto` to clear it.

For the raw diagnostic, click Controllers or run `nativ64-run --list-pads`. Each row shows the backend, the pad name,
its vendor and product IDs, and why it was picked or skipped. SDL rows say `would choose`
because the check does not open the SDL pad. The check does not start the game.

`NATIV64_PAD=auto` is the default. It tries SDL3, or SDL2 if SDL3 is unavailable. SDL maps
8BitDo, Steam, Switch, PlayStation and Xbox pads to Xbox controls. For another layout, put
`gamecontrollerdb.txt` in `~/.config/nativ64-launcher/` (or `$XDG_CONFIG_HOME/nativ64-launcher/`).
SDL also reads `SDL_GAMECONTROLLERCONFIG` and `SDL_GAMECONTROLLERCONFIG_FILE`.
DualSense pads use the Linux driver by default. Set `NATIV64_PAD_PS5_HIDAPI=1` if your
DualSense is accessible only through hidraw.

If no SDL pad matches, auto scans Linux joystick nodes, then event nodes. It skips motion
sensors and touchpads. `NATIV64_PAD=sdl` uses only SDL. `js` reads `/dev/input/js0` with the
old map. `off` or `0` ignores the controller and leaves keyboard and mouse input on.

Auto and SDL prefer Steam's virtual pad when choosing between mapped pads. Set `NATIV64_PAD_INDEX=1` for the second pad on a
backend, or `NATIV64_PAD_NAME=8bitdo` to match part of its name. Case does not matter.
Linux joysticks with flight-stick buttons need an explicit name or index.
Once a pad is in use, plugging in another one does not switch pads. Unplug the current pad first.

If a Steam Controller moves the pointer instead of the gamepad sticks, start the launcher
from Steam as a non-Steam game with a gamepad layout. Or set Steam's Desktop Layout to a
gamepad layout. To use SDL directly with a physical Steam Controller instead, set
`NATIV64_PAD_STEAM_HIDAPI=1`. Otherwise SDL keeps its own Steam HIDAPI default.

## Graphics engine

Choose the engine on the Play page, above the profile list. It can't change while a run is up.

- **larp** draws Direct3D 12 through vkd3d-proton.
- **vkx (experimental)** is the shared port's Vulkan renderer. It needs an NVIDIA card and a
  runner built with vkx. Without either, the launcher greys the choice out and shows why next
  to it, for example "needs an NVIDIA graphics card". It asks the runner with
  `nativ64-run --check --engines` once at start. For the card it uses the same detection as
  Graphics card, and a `card_nvidia` name in `config.toml` counts too.

The launcher remembers the engine you pick across launches. It is not part of any profile. Until
you pick one, the launcher defaults to vkx if it detects an NVIDIA card and the runner supports
vkx. The model name does not matter. Other systems start on larp. If you
picked vkx and it can't run, for example after the NVIDIA card was removed, that session uses
larp. A line on the Play page says so, and the saved choice stays.

Closing the game's window ends the game. The game gets two seconds to quit by itself, then
nativ64 ends it.

Each setting applies to larp, to vkx or to both. Settings shows only the current engine's
settings. A value of the other engine stays saved and comes back when you switch back. A run
gets only its engine's variables. The launcher sets `NATIV64_D3D12` from the choice and ignores
an assignment of it in the extra line, with a warning. History shows old runs as recorded.

Each engine has its own profile list. The list shows the current engine's profiles, and
switching the engine selects the profile you last used with it, or its first profile the first
time. Save, Load, Rename, Delete, Export and Import all work within the current engine's list.
An exported profile file names its engine, and the launcher refuses to import another engine's
profile.
The first launcher that knows engines copies `settings.json` and `presets.json` to
`backup-before-engines/` in the config folder, then keeps `presets.json` as larp's list. vkx's
list is `presets-vkx.json`.

### vkx (experimental)

The launcher owns a vkx run's settings. vkx reads none of its own `GFX_*` variables. The runner
turns the launcher's settings into vkx's device setup and its rule switches.

| Setting | Under vkx |
| --- | --- |
| Upscaler: DLSS, with Upscaler scale | DLSS super resolution. Scale 1 is DLAA, 2/3 quality, 0.58 balanced, 0.5 performance, 1/3 ultra performance; another scale takes the nearest mode; no scale is quality |
| Upscaler: FSR 4 (experimental), FSR 3.1 | None. The game's own upscaler runs |
| DLSS preset | The same render preset |
| DLSS model folders | The same NGX model folders |
| Output resolution | vkx's display size. A wide size also turns on its ultrawide layout, with the HUD centred in 16:9 |
| 4K interface (`NATIV64_VKX_INTERFACE_PLANE`) | On by default. At resolutions other than 3840x2160, vkx scales the 4K menus and HUD to fit the picture. Choose Off to draw them directly into the picture instead. |
| Frame-rate cap | The game's frame-rate limit, paced through Reflex. Above 30 it also turns on the shared port's high frame-rate fixes: the game clock keeps its carried milliseconds, and motion, AI, rope, water and lighting steps follow time |
| Window, Window size, Screen | Fullscreen, or the window's size. A named screen means full screen on it |
| DSP sound level, DSP sound computed | The same. vkx runs use larp's XMA decoder and DSP convolutions for nativ64's sound, as larp runs do |
| Processors | The same, since nativ64 applies them |

vkx always runs on the NVIDIA card. The launcher passes its name in `NATIV64_GPU`, and vkx
takes the Vulkan device of that name. Graphics card is larp's setting and is hidden under vkx.
Native render, Upscaler sharpening, Radar placement, Radar scale, larp's frame generation, larp's
title hooks (cheats, speedometer, frame-rate fixes, water steps, GI cadence, fence wake, cache
flush, title fixes, mouse camera, button prompts), the vkd3d-proton settings, captures and larp's
diagnostics are larp's only. The launcher has no Reflex setting; vkx keeps Reflex on.

Graphics > vkx (experimental) holds vkx's own settings: the game's graphics preset, DLSS frame
generation, DLSS ray reconstruction (it needs Upscaler set to DLSS), and DLSS neural rendering
with its file. "DLSS sees smoke and glass separately" hands DLSS the picture from before the
game draws smoke, dust and glass, with a mask of what they changed. It is off by default while
it is being compared; it needs Upscaler set to DLSS. Graphics > vkx game settings holds the camera's field of view and its scale, and
the game's own settings on top of the preset: global illumination, shadows, ray-traced shadows,
reflections, hair, tessellation, volumetric lighting, ray-tracing detail, texture streaming,
terrain, trees, grass, water, particles, population density, AI, physics, motion blur,
sharpening and level of detail.

Under **Settings > Graphics > vkx (experimental)**:

- **Compute batching** groups compute work to reduce overhead. Auto allows batching with Custom
  shaders and disables it with Translated. If you see square shadows with Custom, try Disabled
  and restart in the same scene. You don't need to rerun Prepare for this change.
- **Graphics state refresh** defaults to Off. For black menus or missing objects, try Compatibility.
  Full refreshes shader parameters before the current draw instead of marking them for the next
  bind. Both modes can slow the game down.
- **Indirect dispatch validation** skips and logs indirect draws and dispatches with excessive
  work counts. It prevents some batching. Leave it off unless troubleshooting.

Under Developer, **GPU resource history** and **GPU checkpoints** help locate a crash. Both disable
compute batching, so leave them off when comparing batching modes.

Under Developer > vkx (experimental), **GPU breadcrumbs** (`NATIV64_VKX_BREADCRUMBS`) controls what
vkx records for a GPU hang. List, the default, marks segment ends. Choose Full to see which operation
the GPU last reached, or Off to disable breadcrumbs. Full can slow the game down. **GPU memory checking**
(`NATIV64_VKX_CHECKING`) turns on write guards and checks for bad render data. Leave it off for play.
The render checks log warnings or errors when they find a problem.

HDR (Graphics > vkx) is Auto by default: the game draws HDR when the system has HDR turned on for its screen.
On asks for HDR whenever the driver offers it, Off keeps SDR. The game's own HDR option still applies.
Each defaults to what vkx does without it.

The camera hook that applies the field of view also turns on with an ultrawide output size,
DLSS ray reconstruction or DLSS frame generation, as the shared port does.

Display > Window and overlays has vkx's performance overlay, drawn over the game in the corner
set by Overlay corner. F9 in the game steps it through Off, FPS, Frame timing and Full, the same
key as larp's performance panel. Performance overlay picks the level a run starts at. Full shows
card memory by use, draw calls, dispatches and the shaders built. Its game, render and GPU time
split and its streaming rate stay blank under vkx, which keeps no frame ledger and does not do
the package reads. While vkx builds shaders, a line in that corner reads "Building shaders: N in
progress, M done" and goes 2 seconds after the last build finishes. It shows even with the
overlay off; Shader building line turns it off. Both are drawn on the game's own frames, so
neither shows during the black screen at the start, when the game draws nothing yet. The run log
says which level and corner a run started with.

At the start of a vkx run with DLSS on, the run log has one `nativ64-vkx: DLSS started [...],
created at WxH [...]` line: the features the card started, each created once before the game
runs, with NGX's error for any that failed.

Neural rendering needs NVIDIA's Windows DLSS 5 file `nvngx_dlssnr.dll`, from a game you own that
includes DLSS 5. With no path set, the runner looks in `lib/dlss-nr/` of its package, then in
`~/.local/share/nativ64/dlss-nr/`, or `$XDG_DATA_HOME/nativ64/dlss-nr/` when that is set. The
launcher asks the runner where it found the file and shows it as the setting's first choice
(Found: ...). With neural rendering on and no file found, the Play page says where it looked. nativ64 loads only a
build whose SHA-256 it knows. It refuses any other file and logs that file's hash.

Shaders picks where vkx's shaders come from. Custom, the default, uses the pre-built shaders, one
`.spv` and `.desc` pair per program, from `lib/vkx-shaders/` of the runner's package, then
`~/.local/share/nativ64/vkx-shaders/`. A program with no pre-built shader goes through vkx's own
translator, and so do the two car-glass shaders, which come out without their reflection in the
custom set. Translated sends every program through the translator. You can also type a folder's
full path. The run log names the folder in use.

`--check` on a vkx runner prints the values in effect as `vkx setting:` lines, with a
`vkx note:` line for each setting that has no counterpart.

The larp binary is `nativ64/target/larp/release/nativ64-run`.
Build it from the repository root with this command:

```
./build.sh
```

If the binary is missing, neither the run, the prepare nor the check starts, and the message
gives this command. A `NATIV64_RUN` in the extra line overrides the binary for that run.

Its caches are in
`~/.local/state/nativ64-launcher/larp-cache/`. The translated shaders, the pipelines,
vkd3d-proton's cache and the driver's cache (`nvidia-glcache`, or `mesa-cache` with the
AMD card) all go there. See "Prepare page" below.

The shader cache's key holds the card (`NATIV64_GPU`) and the translator's `LARP_*`
switches. The prepare gets the same values as the run. If you change one of them after a
prepare, the next run translates its shaders again.

The launcher unsets `NATIV64_XG_CONSOLE_DEFAULTS` for larp so XG and the renderer use the same texture layout.

In the Engine group, Upscaler defaults to Off. Off leaves
`LARP_UPSCALER` alone. Without an override the game uses its own upscaler. DLSS sets
`LARP_UPSCALER=dlss` and needs an NVIDIA card. FSR 4 (experimental) sets `LARP_UPSCALER=fsr4`.
If its files are missing or it cannot run on your card, it falls back to FSR 3.1.
FSR 3.1 (`LARP_UPSCALER=fsr`) skips FSR 4 (experimental).
DLSS is experimental too. None of these choices enables frame generation.
The launcher adds `no_descriptor_heap` to `VKD3D_CONFIG` on both cards, even with Upscaler Off.
It keeps any other flags. For experiments, turn on **Allow Vulkan descriptor heap** on the Developer page
or set `NATIV64_VKD3D_DESCRIPTOR_HEAP=1`. This skips the addition without removing an explicit flag.

Under **Render scale (upscaler off)**, choose **Native (full resolution)**
(`LARP_NATIVE_RENDER=1`) to keep TAA2 for anti-aliasing only. At 4K with Upscaler off,
stock TAA2 draws 2560x1440 and native draws 3840x2160. Ultrawide already uses native TAA2 scale.
DLSS, FSR and DittoSR ignore this switch. Restart after changing it.

**Resolution** sets the game's output size (`LARP_RESOLUTION`). Choose 1920x1080,
2560x1440 or 3840x2160 for 16:9. For native ultrawide, choose 2560x1080, 3440x1440
or 5120x1440. The scene fills the wide screen and the HUD stays in a centered 16:9 area
at 100%. The wide modes keep the 3840x2160 UI layout. Restart after changing resolution.
**No launcher override** leaves `LARP_RESOLUTION` unchanged. If it is unset, larp reads
`resolution` from `larp-settings.ini`. Window size is separate.

**Radar placement** and **Radar scale** apply only to native wide output and default to
**Centered 16:9 area** and **100%**. **Screen edges** is experimental. It moves the radar
and other HUD pieces to the screen edges, and now and then a piece of the HUD comes out
stretched for a frame. Neither layout has been checked in play on either console profile.

**Frame-rate cap** limits the game's own frames to 30, 40, 60, 120 or 240 per second.
Game default leaves `LARP_FRAME_RATE` alone. Without an override the game uses 30.
All play profiles use 60. The 120 and 240 fps caps shorten the game clock's smallest
step and have not been tried. If an older preset still has `LARP_FRAME_RATE=60` in
Extra variables, remove that word to use the cap you choose here.

The Engine settings below Frame-rate cap apply only to DLSS and FSR. Default leaves the
variable alone. Render scale sets the input size as a fraction
of the output. At 3840x2160, Performance renders at half size on each side before rounding
to the 16-pixel grid. Native keeps the output size on that grid. You can also type a scale
from 0.33 to 1. Sharpening takes a strength from 0 to 1. Without a saved larp setting or
an environment override, the scale is 0.5 and sharpening is off. Leave sharpening off
for FSR 4 (experimental).

DLSS accepts model presets A through O. Larp asks for M unless you choose another preset.
NGX default lets the driver pick. DLSS jitter can reverse the game's sampling offsets.
To use other model folders, type their paths separated by colons in DLSS model search path.

FSR uses the game's exposure settings unless you change them. You can turn off automatic
exposure or set pre-exposure to a positive number. The Vulkan log records graphics commands
and resources for either upscaler. Leave it off unless you need to diagnose a rendering problem.

For frame generation on Linux, select DLSS or FSR, choose MVFG under Frame generator,
and pick a multiplier. At 2x, larp generates one picture between game frames. At 6x it
generates five. The game still handles input at its own rate. MVFG needs camera data and
motion vectors from the upscaler. Neither NVIDIA DLSS Frame Generation nor AMD FSR Frame
Generation is available in this build. NVIDIA Smooth Motion is a separate driver setting
in Window and overlays.

With MVFG active, you can turn off the copy larp makes before the HUD is drawn. MVFG
uses the picture with the HUD either way. Generated frame timing normally starts when
the first generated frame is ready. Choose When the game presents to time from the game's
frame instead. Leave MVFG rule overrides at Default unless you are comparing how MVFG
handles motion. To combine flags, type their names with commas, for example `noedge,mvflip`.

Use the extra line for other larp switches such as `LARP_LOG`. The engine keeps its own
settings in `~/.local/state/nativ64-launcher/larp-settings.ini` and writes that file with
its defaults at its first run. The launcher does not change that file.

The built-in profiles leave the performance overlay off. Press F9 in the game window to show
or hide it. F10 opens larp's settings menu. The arrows, Enter, Escape and Tab drive it.
The gamepad does not.

The Cheats setting (Sound and game, off by default) adds a Cheats page at the end of that
menu. It restores health, moves the wanted level up or down, changes the weather, moves the
clock forward, spawns five vehicles and adds $10,000 or $1,000,000. Each row runs once when
you press Enter on it. With Cheats off there is no such page and the game's code stays as it is.
The menu does not mark the save as cheated. The money rows add real cash to the player's
inventory, and a save keeps it.

With Cheats on, **Vehicle speed** adds a speedometer to both sizes of larp's F9 panel.
Choose km/h or mph in Gameplay; the default is Off. A dash means there is no checked
reading, including on foot or when the vehicle's motion disagrees with its velocity.

The larp base loads the vkd3d-proton build chosen on the Settings page, `prefix-player` by
default. That build has the same patches as `prefix-diag2` without trace logging or assertions;
the diagnostics profiles switch to `prefix-diag2`. The run's `run.env` names the engine and the binary in its header, and the run
folder starts with `nativ64-run-`. History still lists older `victory-world-*` folders.

If the vkd3d folder name contains a space or colon, the launcher preloads the two libraries
through a symlink under `vkd3d-links` in its state folder. In that case the state path itself
cannot contain a space or colon. Set `XDG_STATE_HOME` to another directory if needed.
`--print-env` creates the same link so you can use the `LD_PRELOAD` value it prints.

## Graphics card

Settings > Graphics card selects the vendor for both Prepare and Play under larp. vkx always
uses the NVIDIA card. With no saved choice,
only AMD and NVIDIA count. An Intel iGPU does not change an AMD default. A recognized AMD iGPU
next to an NVIDIA card does not count as a second vendor. With two discrete vendors or no
supported cards the default stays NVIDIA. An AMD iGPU on its own still selects AMD.

For each vendor the launcher looks up the DRM device in `pci.ids`. It takes the bracketed model
name up to the first slash, such as `GeForce RTX 4080` or `Radeon RX 7900 XT`. Without a model
it uses `NVIDIA` or `AMD`. Settings shows the name that Prepare and Play get in `NATIV64_GPU`.

To override a name, set `card_nvidia` or `card_amd` in `config.toml`. A nonblank config value
wins over `NATIV64_CARD_NVIDIA` or `NATIV64_CARD_AMD` in the environment. A nonblank
environment value wins over detection. Use text common to the Vulkan and `pci.ids` names.
`NATIV64_GPU` on the extra line still overrides the chosen name.

Each card's driver keeps its shader cache in a folder of the title's own, inside `larp-cache`.
NVIDIA's driver uses `nvidia-glcache`. The launcher names it in `__GL_SHADER_DISK_CACHE_PATH`, sets
`__GL_SHADER_DISK_CACHE_SIZE` to 16 GiB and `__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1`. Mesa's
driver uses `mesa-cache`. The launcher names it in `MESA_SHADER_CACHE_DIR` and sets
`MESA_SHADER_CACHE_MAX_SIZE=16G`. Mesa's own limit is 1 GB, and NVIDIA's cache of this
title already holds 1.2 GB.

With NVIDIA chosen, the run's environment is the same as before this setting existed. With
AMD the run gets what the runs of 2026-12-01 used:

- `NATIV64_GPU` names the card.
- `VK_DRIVER_FILES` and `VK_ICD_FILENAMES` name Mesa's radv manifest in
  `/usr/share/vulkan/icd.d`, so the run sees no other Vulkan driver.
- `VK_LOADER_LAYERS_DISABLE` turns NVIDIA's Vulkan layers off.
- `DRI_PRIME` points Mesa at the matching AMD render node. The launcher prefers discrete
  graphics, then the largest `mem_info_vram_total`. It recognizes integrated graphics by the
  PCI device description or firmware label, not by which card drives the boot display.
  To specify the address yourself, set `card_amd_pci = "0000:05:00.0"` in `config.toml`.
- The `NVPRESENT_*` and `__GL_*` variables the settings would set are unset, such as Smooth
  Motion. A note in the box of differences names each one.

If the launcher finds no radv manifest, or no unique preferred AMD card of that name, it leaves
that variable out. The Play page shows the reason under Graphics card. The extra line
wins over these settings.

Each card needs its own prepare. The translated shaders of both cards stay side by side.
The pipeline library and vkd3d-proton's cache are one file each, and their owners start
them again when the card changes. So the first run after a switch of card is slower, even
after a prepare. When a prepare the launcher started ends with everything done, the
launcher writes the card it was for into `prepare-card.txt` in the engine's cache folder.
If that card is not the chosen one, the Play page says the last prepare was for another
card. With no such file, the last prepare counts as NVIDIA's, because every prepare before
this setting was for the RTX 5090. The larp base's own stamp also names the card, and the
launcher checks it too.

`--card nvidia` or `--card amd` saves the choice from the command line.

All built-in profiles use the older descriptor path by default.
On the older path the stock builds take at most 1,000,000 views in a
heap, which is what the larp base asks for. Under "vkd3d-proton build", `prefix-bigheap` and
`prefix-v32-bigheap` take 2^22 views.

## Built-in profiles

Choose your card and output size. A name without a suffix leaves Upscaler
at Off: the title uses its own upscaler unless you override it in the environment.
For full resolution with the title's anti-aliasing, choose the matching `native` profile:
NVIDIA 1080p native, NVIDIA 1440p native, AMD 1080p native or AMD 1440p native.
Each changes only `LARP_NATIVE_RENDER` from the plain profile. The GPU draws 2.25 times
as many scene pixels. There is no 4K native profile. With the TAA2 scale patched to 1.0,
any render larger than 2560x1440 smears textures across the screen: 4K native at
3840x2160 does, with or without Smooth Motion, and so does 3440x1440 ultrawide. Stock 4K
renders 2560x1440 and is clean, as are 4K DLSS and 4K FSR. The cause is not found yet;
something in the title probably stays sized for a 2560x1440 render.
To help find it, **Pool check** (`LARP_POOL_CHECK=1`, Advanced, Diagnostics) logs reads of
shared render targets that nothing wrote this frame or that another target on the same
memory overwrote. Turn it on for a 4K native test run only.
The three AMD FSR profiles select FSR 4 (experimental) and fall back to FSR 3.1 if the FSR 4 (experimental) files are not installed.

| Output | Title's upscaler | DLSS or FSR | DLSS or FSR render size |
| --- | --- | --- | --- |
| 1920x1080 | NVIDIA 1080p, AMD 1080p | NVIDIA 1080p DLSS, AMD 1080p FSR | Native, 1920x1072 on the 16-pixel grid |
| 2560x1440 | NVIDIA 1440p, AMD 1440p | NVIDIA 1440p DLSS, AMD 1440p FSR | Quality, 1712x960 |
| 3840x2160 | NVIDIA 4K, AMD 4K | NVIDIA 4K DLSS, AMD 4K FSR | Quality, 2560x1440 |

All eighteen open fullscreen with a 60 fps cap and the same audio settings. AMD selects Mesa
and its shader cache. NVIDIA selects the NVIDIA driver cache. Smooth Motion stays off.
Sharpening, the DLSS model and frame generation keep their defaults. None of the eighteen
has been played. The DLSS and FSR scale choices come from a CPU-bound 1080p run on the
RTX 5090. At about 50 fps, the GPU needed only 2 ms per frame.

Frame captures, write-watch history, vkd3d-proton fault reports and the hang watcher are
off by default, including in all play profiles.

Linux chooses which CPUs run the title's threads. To use the CPU masks the title asks for,
turn on **Apply the title's thread affinity** (`NATIV64_THREAD_AFFINITY=1`). This does not
change thread priorities.

**Processors the game sees** (`NATIV64_CPU_LIMIT`) sets how many processors the game is told
about. The default is all of this PC's processors but one, at most 31, the most the game's
processor mask can take; 16 ran about a fifth slower at 1440p. Pick another count or type one
from 1 to 31.

**Fixes from the shared port** on the Sound and game page: frame-rate fixes, water steps at
30 Hz, GI probe budgets that follow frame time, a render thread that wakes on the GPU's
signal and a skipped per-frame cache flush are on unless you turn them off. **Game bug fixes**
(17 fixes for bugs the console version also has) is off in a fresh launcher and on in every
built-in profile. Each profile writes all six out, so loading one turns them back on.

The four `native` profiles also hold up to 6 GB of released textures
(`LARP_HOLD_RELEASED_MB=6144`, default 2 GB). In a 1440p native run with texture flashing,
larp turned down 36,718 holds at the 2 GB cap. A cap you give is not scaled to the card, but
the hold still lets textures go when the card runs short of memory. The diagnostics profiles
turn on **Pool check**.

A built-in profile cannot be deleted or changed from the launcher. If you save a preset
under a built-in's name, your preset takes its place in the list. Delete yours and the
built-in comes back.

The profiles are in `launcher/nativ64_launcher/profiles.toml`. A profile can start from another
profile or from a preset of yours. It overrides individual settings and can append extra
variables. A comment above each value or group of values says where it comes
from and how sure it is. A test checks every name and value against the settings table.

### vkx profiles

vkx has its own list, and it starts at vkx 1440p DLSS. vkx runs on the NVIDIA card only, so
its profiles name no card.

| Profile | Output | DLSS render size |
| --- | --- | --- |
| vkx 1440p DLSS | 2560x1440 | Quality, 1707x960 |
| vkx 1080p DLSS | 1920x1080 | DLAA, 1920x1080 |
| vkx 4K DLSS | 3840x2160 | Performance, 1920x1080 |
| vkx 1440p DLSS 5 | 2560x1440 | DLAA, 2560x1440, with DLSS 5 neural rendering |
| vkx diagnostics | 2560x1440 | Quality, 1707x960 |

All five turn on ray reconstruction and "DLSS sees smoke and glass separately", and cap the
frame rate at 60. Without a cap the game holds 30. The graphics preset stays at Medium and the
window keeps its default. Only vkx 1440p DLSS 5 has been played, at 35 to 43 fps on an RTX 5090.
DLAA with ray reconstruction at 1440p ran at 38 to 40 fps, so the 1440p and 4K profiles render
smaller scenes. vkx 1440p DLSS 5 needs the Neural rendering file. None of them turns on DLSS
frame generation: in the two runs with it at 4x, it made no frames.

DLSS needs NVIDIA's DLSS libraries: `libnvidia-ngx-dlss.so` for upscaling, `libnvidia-ngx-dlssd.so` for ray
reconstruction and `libnvidia-ngx-dlssg.so` for frame generation. The NVIDIA driver does not include them. They
come with NVIDIA's DLSS SDK (github.com/NVIDIA/DLSS, folder `lib/Linux_x86_64/rel`). Copy them to
`/usr/share/nvidia/ngx`, or to a folder of your own and type that folder into **DLSS model search path**.
Without them vkx turns DLSS off for the run, says so in the log, and the game's own upscaler runs.

The **vkx RTX 30/40 Compatibility (experimental)** profile starts from defaults with Custom
shaders, 1080p SDR, a 60 fps cap, 4K interface off, Compatibility refresh and indirect dispatch
validation. It does not fix a startup error about ReBAR placement. If vkx cannot start, choose
larp on Play and load an NVIDIA profile.

**vkx Square shadows (disable batching)** changes only Compute batching to Disabled. It keeps
your shader choice, resolution and Extra variables. Remove any `NATIV64_VKX_NO_COMPUTE_BATCH`
override from Extra variables first. Return to Auto to undo the change.

The vkx diagnostics profile adds GPU memory checking, resource history, checkpoints, full GPU
breadcrumbs, the hang watcher and frame timing to vkx 1440p DLSS. Load a play profile again after
collecting the logs.

### Reporting a problem

To report a crash or freeze, load `NVIDIA diagnostics` or `AMD diagnostics`
for your card and reproduce the problem. Both use the matching 1440p play settings.
They select the `prefix-diag2` build, turn on captures, write-watch history, the hang watcher
and extra logging.
Expect slower play and bigger logs. Send the run's `title.log`, or run
`nativ64-launcher --zip-logs` to package the latest run's logs without screenshots or saves.

The regular runner saves PNG frames. For render-target and operation dumps, build with
`--features larp-diagnostics --target-dir target/larp-diag` and set `NATIV64_RUN`
in the extra line to that runner's full path.

## Play, Stop and Check

The launcher opens on Play. The first row checks `MicrosoftGame.config` and the executable
it names. If a drive was disconnected, mount it and click **Check folder again**.
To change folders, use `--game-dir DIR` or edit `game_dir` in `config.toml` and reopen
the launcher. In the simple view, Play and Prepare stay off until the files are readable.

Graphics card offers Automatic or a saved vendor. Shaders tells you whether Prepare
has run for this card and runner. **Shader details** opens the Prepare page. Controller
shows the saved pad or Automatic. Detection runs only when you ask for it.

Play and Stop work from every page.

**Play** refuses to start while a run or a prepare is up. Otherwise it:

1. makes a run folder `~/.local/state/nativ64-launcher/nativ64-run-XXXXXX/`,
2. writes `run.env` there (what differs from the defaults, then the full environment),
3. starts the hang watcher, if it is on,
4. starts `run-native.sh` in the game folder, with its output in `title.log`.

The run keeps going if you close the launcher. When you open the launcher again, it finds
the run again.

The Play page shows the run time and the latest frame rate. **Show log** opens the
last lines of output.

**Stop** asks the game to close. If it does not, press **Force stop** to send SIGKILL.

**Check** runs the import check without opening a game window. Find it under
Settings > Advanced. It leaves you on the
same page and puts the output in the Play log.

The hang watcher waits until loading has begun. If the log then shows no progress for
20 seconds while the title is up, it writes every thread's stack (with `gdb`) to
`stacks-1.txt`, and later `stacks-2.txt`, in the run folder. Its own messages go to
`watch.log`.

## Prepare page

Each engine has its own prepare, and the page follows the engine picked on the Play page.

### Under vkx

vkx's prepare builds the game's shaders into vkx's pipeline cache without starting the
game. It reads the game's own list of the shaders it builds at start (in `shaders.rpf`,
19,481 of them) and compiles each one on all processors but two. The game then loads them
from the cache instead of compiling them behind a black screen. On this PC a start with an
empty cache spent about 8 minutes loading, and a start with the cache a run had filled was in
the world after about 40 seconds.

The first prepare took 4 minutes 54 seconds and needed about 7 GB of memory. A prepare over a
full cache only checks and ends in a few seconds. Run it again after a driver update or after
clearing the cache folder (`~/.cache/nativ64/vkx-pipelines` unless
`NATIV64_VKX_PIPELINE_CACHE` names another).

The first prepare has to guess what each pixel shader draws to. It made about two thirds of
what a played run stores; the rest still compiles while the game loads. Each vkx run keeps the
pipelines the game built in `pipelines.capture` in the same folder, and the next prepare
builds every pixel shader the way the game drew it.

The stamp is `prepare-stamp.txt` in the same folder. **Delete shader cache and prepare again**
is larp's and is hidden under vkx.

### Under larp

The larp prepare translates the title's shaders into the larp base's
shader cache ahead of a run and does not start the title, so the first run after a rebuild
translates nothing. It runs `nativ64-run --prepare` with the larp binary and the
environment the next run gets. It does not raise the frame rate, and it makes no pipelines.
The driver still builds them during the first run.

It reads the shaders from the game files (`shaders.rpf`, the executable and two DLLs). On
this PC that is about 26,000 containers. They took 73 seconds the first time, with the
files already in memory, and take under a second once they are translated. A shader that
fails is counted and named by its hash, and the prepare goes on.

Press **Prepare** to start. The bar follows the translation, the line under it gives the
counts, and the box shows the last lines of output. **Stop** lets the program finish the
item in hand and end. The cache stays usable, and the next prepare goes on from there.

Use **Delete shader cache and prepare again** only after a driver update or crash has damaged
the cache. Normal updates rebuild what changed. The confirmation lists the cache entries and
their size. Clearing them starts a fresh Prepare for the selected card.

Play is off while a prepare runs, and Prepare is off while a run is up. A line next to the
buttons says why. A prepare also stops by itself when a play run starts from elsewhere.

The program exits with 0 when it did everything, 3 when it failed, 4 when it was stopped
and 5 when it refused to start because a run or another prepare was up.

When a prepare ends with everything done, it writes `larp-cache/prepare-stamp.txt`. That
file names the binary by path, size and time, and the card it translated for. The Play page
shows a hint when the binary no longer matches the stamp, or when the last prepare was for
the other card (see "Graphics card").

To run it by hand from the game folder, give it a run's environment, for example the one
`--print-env` prints:

```
NATIV64_D3D12=larp NATIV64_GPU="RTX 5090" nativ64/target/larp/release/nativ64-run --prepare
```

## History page

Each run folder with a `title.log` is one row, newest first. The columns are: start time,
length, exit code, median frame rate in the front end and in the world, the world's
minimum and quartiles, whether a save was written, and what differed from the defaults.

A world frame is a frame-rate line with more than 500 draws. The front end is every
frame-rate line before the first world frame. "unknown" in the last column means the folder
has no `run.env`. Runs started by the old `play-run.sh` script have that script's older `run.env` format, which the page also reads.

The launcher reads the logs in the background. It caches each run's summary in
`~/.local/state/nativ64-launcher/launcher/history-cache.json` and reads a log again only
when its size or time changes. "Open run folder" and "Open frames folder" open the run's
folders in the file manager.

## Saves page

The folder shown here is the one Play uses. If you set `XDG_DATA_HOME` in the extra
environment line, the list, **Open save folder**, backup, restore and import all use
that location. The usual folder is `~/.local/share/nativ64/`.

**Back up now** copies the current saves to a dated folder under `backups/`.
**Restore chosen backup** replaces the current saves with that copy. Close the game
first. Restore asks for confirmation. It backs up the current saves, then moves the
originals into `.restore-old-*` in the save folder. If restore puts all the originals back, it removes the empty folder.
Otherwise, keep that folder until you have checked your saves.
If restore stops halfway, don't start the game. If the save folder previously
contained saves, choose the `before-restore` backup to get them back. If the backup
is missing, the notice shows where to look.
A full restore clears old partial restore notices for this folder. It does not
remove retained originals. If restore succeeds but the notice cannot be cleared,
the chosen saves are already in place. If the launcher cannot confirm completion
when you reopen it, it shows the safety backup path only if that backup is still
there and passes the same check as Restore. Otherwise it reports no usable backup
at the recorded location.

### Import from larp (Wine/Windows)

Close the game in both larp and nativ64. Click **Import from larp (Wine/Windows)…**.
The launcher checks known prefixes and lists the readable container count and last save
time for each source. For versioned saves, that time comes from the committed manifest.
If you see more than one source, choose one. **Scan more drives** checks other locations.
With **Choose folder…**, you can pick a Wine prefix, a larp install, `data`, a title ID
folder or `saves` itself. The converter opens the source files for reading. A link in
a chosen source can lead outside that folder. Keep the source, native saves and
backup storage separate. Do not move folders, change links or change mounts during import.

Click **Preview import**. Check the destination path beside each slot. Existing slots
stay as they are unless you select **Overwrite existing containers**. Import won't use
a source file that is also a file in the native title folder, even under another mount name.

Leave the config ID box empty for a normal import. A source folder named `default` then goes
to the ID the game itself uses, `00000000-0000-0000-0000-00007952987a` (its TitleId in a zero
GUID), where the game finds it. To pick another, enter it with its exact case: `~none` for no
ID, `default` for that literal ID, or `default=ID` for a different provider. A folder that
differs only in case needs an explicit choice too.
For several configurations, enter one choice per line. Preview again before you import.
If a manifest exceeds 16 MiB, the launcher refuses the import instead of using an older save.

Import switches the entire `<exe stem>.gamesave` folder in one rename. It keeps the old
folder in a dated backup alongside copies of the other saves. If another program has a
bind mount of the old folder, the mount still points to the original files. Writing
through it changes the backup only if import moved the original folder into the backup.
A rename cannot cross filesystems or separate subvolumes. In that case, import copies
the backup before the switch. Writes through the mount do not change that copy.
Import keeps the original title folder under
`.import-original-*` on the save drive. The report gives both paths. Import and restore
refuse to move saves that contain another mount. If the backup folder is not writable,
import stops before replacing the current saves.

You can cancel while files are being copied. Once the switch begins, wait for the
result. "Backup available to Restore" names a backup you can choose on the Saves page.
If the report says "New saves installed" and gives a workspace path instead, keep that
folder. The previous title may be under `next` or `prior/<exe stem>.gamesave` there.
The launcher also lists `.import-work-*` folders after an interruption. A workspace
is not a backup you can select in Restore.

Play in this launcher shares the save lock. A game started another way does not.

From the command line:

```sh
nativ64-launcher [--game-dir DIR] --import-saves [--scan-deep]
nativ64-launcher [--game-dir DIR] --import-saves SRC [--dry-run] [--overwrite] [--config ID]...
```

The first command lists sources. The second imports from the folder you name. Use
`--dry-run` to see the paths without writing. Repeat `--config` for additional IDs.
If the launcher reports an outdated converter, rebuild the [larp runner](#graphics-engine).

## Files page

This page checks the game files against a checksum list at
`~/.local/state/nativ64-launcher/checksums/xbox-1.0.2.1.txt`. Each line is
`<sha256> <bytes> <path>`, with the path relative to the game folder. Lines starting with
`#` are comments. The launcher reads backslashes in paths as `/`. If the list is missing,
the Files page is hidden. The list stays on your computer and is not part of the repository.

- **Quick check** compares names and sizes, and takes a moment.
- **Full check** computes the SHA-256 of every file. It runs in the background at idle I/O
  priority, shows its progress, and stops when you press Cancel. For the whole title
  (about 224 GB) it takes a long time.

## Your user name in paths

The window never shows your home folder's path. `/home/<name>/…` reads `~/…` in the log
lines, the run folder, the differences and every other label, so a screenshot or a pasted
log does not carry your name. Your name as a folder of another path, such as
`/run/media/<name>/disk`, reads `user`. The log lines and messages that `--prepare`,
`--play`, `--stop` and `--check` print are masked the same way.

The files are not changed: `title.log`, `run.env` and the prepare log on disk keep the real
paths, and so do `--print-env` and the run folder `--play` prints, because other programs
read those. Mask a log file yourself before you send it, for example with
`sed "s#$HOME#~#g" title.log`.

## Files the launcher uses

| Path | What it holds |
| --- | --- |
| `~/.local/state/nativ64-launcher/victory-settings.txt.imported` | Original settings file after import |
| `~/.config/nativ64-launcher/settings.json` | All launcher switch values and extra variables |
| `~/.config/nativ64-launcher/presets.json` | larp's presets |
| `~/.config/nativ64-launcher/presets-vkx.json` | vkx's presets |
| `~/.config/nativ64-launcher/backup-before-engines/` | `settings.json` and `presets.json` as they were before the engines' separate lists |
| `~/.config/nativ64-launcher/config.toml` | Optional: game folder, vkd3d-proton folder, card names, the AMD card's address |
| `~/.local/state/nativ64-launcher/nativ64-run-*/` | One folder per run |
| `~/.local/state/nativ64-launcher/launcher/` | The current run, the current prepare and its log (`prepare.log`, the one before in `prepare.log.1`), and the history cache |
| `~/.local/state/nativ64-launcher/larp-cache/` | The larp base's caches, the driver's cache (`nvidia-glcache` or `mesa-cache`); `prepare.lock`, `prepare-stamp.txt` and `prepare-card.txt` |
| `~/.local/state/nativ64-launcher/larp-settings.ini` | The larp base's own settings |
| `~/.local/share/nativ64/backups/` | Save backups |

## Tests

```
cd nativ64/launcher
QT_QPA_PLATFORM=offscreen python3 -m unittest discover -s tests
```

The tests never start the title or a real prepare. They use a fake run command, a fake
prepare program, fake binaries and temporary home folders.
