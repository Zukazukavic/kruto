# Launcher

The launcher is a small window for picking the title's settings and starting a play run,
so you do not have to change a setting in game and restart. It runs larp over vkd3d-proton.

## Starting it

```
nativ64/launcher/nativ64-launcher
```

It needs Python 3.11 or later and PySide6 (Qt 6). It takes the folder that holds the
`nativ64` checkout as the game folder. To use another folder, pass
`--game-dir DIR`, or write it in `~/.config/nativ64-launcher/config.toml`:

```toml
game_dir = "/path/to/game"
# vkd3d_root = "~/.local/state/nativ64-launcher/vkd3d-native"
# card_nvidia = "RTX 5090"    # part of each card's name (see "Graphics card")
# card_amd = "RX 9070"
# card_amd_pci = "0000:05:00.0"  # the AMD card's address, if the launcher does not find it
```

To add it to the desktop menu, run it once with `--install-desktop-entry`. That writes
`nativ64-launcher.desktop` into `~/.local/share/applications` (or
`$XDG_DATA_HOME/applications`).

The launcher and game windows both show `nativ64 launcher 1.0.0`. To rename only the game
window, set `NATIV64_WINDOW_TITLE="My window"` under "Extra variables".

The Help tab after Files shows the launcher version, licences and project link.

The same actions work without the window:

| Option | What it does |
| --- | --- |
| `--version` | Prints the launcher name and version |
| `--print-env` | Prints the environment the next run gets (`-u VAR` lines are unset) |
| `--play` | Starts a run with the current settings and prints its folder |
| `--prepare` | Runs a prepare with the current settings, prints its lines and returns its exit code |
| `--stop` | Sends SIGTERM to a prepare if one is up, else to the title of the run the launcher started (`--stop --kill`: SIGKILL) |
| `--history` | Lists past runs |
| `--zip-logs [RUN]` | Zips the logs of the newest run, or of the run folder you name, and `victory-settings.txt` into `<run>-logs.zip` in the state folder. Your home folder becomes `~` and your user name `user`. Pictures and saves stay out. It lists each file it added |
| `--check` | Runs `run-native.sh --check`, the import check, with the larp binary. It opens no window |
| `--card nvidia\|amd` | Saves the card for runs and prepares |
| `--presets` | Lists the presets, yours and the built-in profiles. Each built-in is marked, with whether it has been played |
| `--load-preset NAME` | Loads a preset or built-in profile, as "Load" does. It comes before `--card`, so `--load-preset diagnostics --card amd` works |

## Settings page

Each setting has a description and a list of values. The default value is marked
"(default)". Settings marked "experiment" have not been tried in the world yet, or are
being measured one run at a time. You can also type into "Screen" the connector name of a
screen. The launcher saves it when you press Enter or leave the box.

A change is saved as soon as you make it:

- The launcher keeps the DSP and refresh-check settings in
  `~/.local/state/nativ64-launcher/victory-settings.txt`. It reads those settings and
  the Win32 shim's library overrides. It leaves retired keys on disk without applying them.
- Other settings (window mode, the glue's `NATIV64_*` switches, the vkd3d-proton build,
  captures, the hang watcher, the extra line) go into
  `~/.config/nativ64-launcher/settings.json`.

"Extra variables" takes any `VAR=value` words, and `-u VAR` to unset one. The launcher applies
them last. It always unsets `NATIV64_INPUT_SCRIPT` and `NATIV64_INPUT_SOCKET`, so a run
takes manual input only.

The box on the right lists what the next run will do differently from the defaults, and
where each difference comes from. "Back to defaults" resets every setting the launcher
knows and empties the extra line. It leaves lines it does not know in
`victory-settings.txt`.

Presets save the current settings under a name. "Load" puts them back. "Delete" removes
the preset. The launcher keeps presets in `~/.config/nativ64-launcher/presets.json`. The
list also holds the built-in profiles (see "Built-in profiles").

To add a setting, add one `[[switch]]` entry to `launcher/nativ64_launcher/switches.toml`
and record its reader in [the settings index](setting-readers.tsv). The index also covers
the launcher and runner CLI, runtime variables read by the host crates, and the settings
passed to larp in the built-in profiles. External source locations use `larp-native` at `a2c29b2d` and vkd3d-proton at `71cae09`.

## Graphics engine

The launcher sets `NATIV64_D3D12=larp`. Saved settings and presets still load: the launcher
uses the settings it recognizes and ignores the rest. The runner accepts `larp` or an
unset `NATIV64_D3D12`. The launcher warns and ignores other assignments in the extra line,
including an empty value. Passing one directly to the runner exits with status 64. History
shows old runs as recorded.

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

The launcher unsets `VICTORY_XG_CONSOLE_DEFAULTS` for larp so XG and the renderer use the same texture layout.

In the Engine group, Upscaler defaults to Off. Off leaves
`LARP_UPSCALER` alone. Without an override the game uses its own upscaler. DLSS sets
`LARP_UPSCALER=dlss` for NVIDIA Super Resolution. FSR 3.1 sets `LARP_UPSCALER=fsr` for
FidelityFX Super Resolution on either card. Both are experimental. Neither enables frame
generation. When the run selects DLSS or FSR, the launcher adds `no_descriptor_heap` to
`VKD3D_CONFIG` and keeps the other flags. This also applies to an inherited upscaler choice.

**Resolution**, just below Upscaler, sets the size the game draws at. Choose 1920x1080,
2560x1440 or 3840x2160. A smaller size does not shrink every menu or HUD image. Game
default leaves `LARP_RESOLUTION` alone. Without an override the game picks 3840x2160.
Window size is separate: it sizes the Wayland window, not the scene.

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
an environment override, the scale is 0.5 and sharpening is off.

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

The Cheats setting (Gameplay group, off by default) adds a Cheats page at the end of that
menu. It restores health, moves the wanted level up or down, changes the weather, moves the
clock forward, spawns five vehicles and adds $10,000 or $1,000,000. Each row runs once when
you press Enter on it. With Cheats off there is no such page and the game's code stays as it is.
The menu does not mark the save as cheated. The money rows add real cash to the player's
inventory, and a save keeps it.

With Cheats on, **Vehicle speed** adds a speedometer to both sizes of larp's F9 panel.
Choose km/h or mph in Gameplay; the default is Off. A dash means there is no checked
reading, including on foot or when the vehicle's motion disagrees with its velocity.

The larp base loads the vkd3d-proton build chosen on the Settings page, `prefix-diag2` by
default. The run's `run.env` names the engine and the binary in its header, and the run
folder keeps its `victory-world-` name.

## Graphics card

"Graphics card" decides which card runs the
title, for the run and for the prepare. NVIDIA is the default. Both cards have been used with larp.

The launcher picks the card by giving `NATIV64_GPU` a part of the card's name. These parts
are "RTX 5090" for NVIDIA and "RX 9070" for AMD. On another computer, write the names in
`config.toml` as `card_nvidia` and `card_amd`. The name must be part of both the card's
Vulkan name and its name in `pci.ids`. "RX 9070" is, but "RX 9070 XT" is not, because
`pci.ids` writes "RX 9070/9070 XT". The setting's description shows the names in use. A
`NATIV64_GPU` in the extra line still wins.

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
- `DRI_PRIME` points Mesa at the card's PCI address. The launcher finds the AMD card whose
  `pci.ids` name holds the card's name, so the integrated Radeon is left out. To give the
  address yourself, write it in `config.toml` as `card_amd_pci = "0000:05:00.0"`.
- The `NVPRESENT_*` and `__GL_*` variables the settings would set are unset, such as Smooth
  Motion. A note in the box of differences names each one.

If the launcher finds no radv manifest, or not exactly one AMD card of that name, it leaves
that variable out and says so in the box of differences. The extra line wins over all of
these.

Each card needs its own prepare. The translated shaders of both cards stay side by side.
The pipeline library and vkd3d-proton's cache are one file each, and their owners start
them again when the card changes. So the first run after a switch of card is slower, even
after a prepare. When a prepare the launcher started ends with everything done, the
launcher writes the card it was for into `prepare-card.txt` in the engine's cache folder.
If that card is not the chosen one, the Run page says the last prepare was for another
card. With no such file, the last prepare counts as NVIDIA's, because every prepare before
this setting was for the RTX 5090. The larp base's own stamp also names the card, and the
launcher checks it too.

`--card nvidia` or `--card amd` saves the choice from the command line.

Under "vkd3d-proton fault report", "Fault, no descriptor heap" keeps vkd3d-proton on its
older descriptor path. On radv, the newer path deforms the characters' mouths (run kHqDK7),
and on NVIDIA it drew red lines where floor and wing textures meet (runs oD0HWn, IbIdJt). All
twelve play profiles set it, even with Upscaler Off. On the older path the stock builds take at most 1,000,000 views in a
heap, which is what the larp base asks for. Under "vkd3d-proton build", `prefix-bigheap` and
`prefix-v32-bigheap` take 2^22 views.

## Built-in profiles

Choose your card and output size. A name without a DLSS or FSR suffix leaves Upscaler
at Off: the title uses its own upscaler unless you override it in the environment.
The plain profiles set neither render scale nor sharpening.

| Output | Title's upscaler | DLSS or FSR | DLSS or FSR render size |
| --- | --- | --- | --- |
| 1920x1080 | NVIDIA 1080p, AMD 1080p | NVIDIA 1080p DLSS, AMD 1080p FSR | Native, 1920x1072 on the 16-pixel grid |
| 2560x1440 | NVIDIA 1440p, AMD 1440p | NVIDIA 1440p DLSS, AMD 1440p FSR | Quality, 1712x960 |
| 3840x2160 | NVIDIA 4K, AMD 4K | NVIDIA 4K DLSS, AMD 4K FSR | Quality, 2560x1440 |

All twelve open fullscreen with a 60 fps cap and the same audio settings. AMD selects Mesa
and its shader cache. NVIDIA selects the NVIDIA driver cache and enables Smooth Motion.
Sharpening, the DLSS model and frame generation keep their defaults. None of the twelve
has been played. The DLSS and FSR scale choices come from a CPU-bound 1080p run on the
RTX 5090. At about 50 fps, the GPU needed only 2 ms per frame.

The "diagnostics" profile starts from the defaults and enables larp
debug logs and vkd3d-proton fault breadcrumbs. Select the card after loading it. The
profile changes settings, not binaries. To use diagnostics compiled into larp, build
with `--features larp-diagnostics --target-dir target/larp-diag` and set `NATIV64_RUN`
in the extra line to that runner's full path.

A built-in profile cannot be deleted or changed from the launcher. If you save a preset
under a built-in's name, your preset takes its place in the list. Delete yours and the
built-in comes back.

The profiles are in `launcher/nativ64_launcher/profiles.toml`. A profile can start from another
profile or from a preset of yours. It overrides individual settings and can append extra
variables. A comment above each value or group of values says where it comes
from and how sure it is. A test checks every name and value against the settings table.

## Play, Stop and Check

The buttons at the bottom work from every page.

**Play** refuses to start while a run or a prepare is up. Otherwise it:

1. makes a run folder `~/.local/state/nativ64-launcher/victory-world-XXXXXX/`,
2. writes `run.env` there (what differs from the defaults, then the full environment),
3. starts the hang watcher, if it is on,
4. starts `run-native.sh` in the game folder, with its output in `title.log`.

The run keeps going if you close the launcher. When you open the launcher again, it finds
the run again.

The **Run** page shows the state, the time since the start, the latest frame-rate line and
the last lines of the log. When the run ends it shows the exit code and a one-line summary.
The page also says when the larp binary needs a new prepare.

**Stop** sends SIGTERM to the `nativ64-run` of that run only. After that, the button reads
"Kill (SIGKILL)", and a second click kills the run. The launcher never signals a process it
did not start.

**Check** runs `run-native.sh --check` without a display, with the larp binary,
and shows the result on the Run page.

The hang watcher waits until loading has begun. If the log then shows no progress for
20 seconds while the title is up, it writes every thread's stack (with `gdb`) to
`stacks-1.txt`, and later `stacks-2.txt`, in the run folder. Its own messages go to
`watch.log`.

## Prepare page

Only the larp base has a prepare. It translates the title's shaders into the larp base's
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

Play is off while a prepare runs, and Prepare is off while a run is up. A line next to the
buttons says why. A prepare also stops by itself when a play run starts from elsewhere.

The program exits with 0 when it did everything, 3 when it failed, 4 when it was stopped
and 5 when it refused to start because a run or another prepare was up.

When a prepare ends with everything done, it writes `larp-cache/prepare-stamp.txt`. That
file names the binary by path, size and time, and the card it translated for. The Run page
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

This page lists what is in the save folder, `~/.local/share/nativ64/`.

- "Back up now" copies it to `~/.local/share/nativ64/backups/<date>_<time>/`.
- "Restore chosen backup" puts a backup back. It works only when no run is up, and asks
  first. Before it replaces anything, it backs up the current saves to
  `backups/<date>_<time>-before-restore/`.

Nothing else in the launcher writes to the save folder.

## Files page

This page checks the game files against a checksum list at
`~/.local/state/nativ64-launcher/checksums/xbox-1.0.2.1.txt`. Each line is
`<sha256> <bytes> <path>`, with the path relative to the game folder. Lines starting with
`#` are comments. The launcher reads backslashes in paths as `/`. If the list is missing, the page
says where to put it. The list stays on your computer and is not part of the repository.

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
| `~/.local/state/nativ64-launcher/victory-settings.txt` | DSP and refresh-check settings, plus lines kept from older installs |
| `~/.config/nativ64-launcher/settings.json` | The launcher's other settings |
| `~/.config/nativ64-launcher/presets.json` | Presets |
| `~/.config/nativ64-launcher/config.toml` | Optional: game folder, vkd3d-proton folder, card names, the AMD card's address |
| `~/.local/state/nativ64-launcher/victory-world-*/` | One folder per run |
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
