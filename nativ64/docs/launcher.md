# Launcher

The launcher is a small window for picking the title's settings and starting a play run,
so you do not have to change a setting in game and restart. It has two graphics engines:
the larp base, the default, and Native Vulkan (see "Graphics engine").

## Starting it

```
nativ64/launcher/nativ64-launcher
```

It needs Python 3.11 or later and PySide6 (Qt 6). It takes the folder that holds the
`nativ64` checkout as the game folder. To use another folder, pass
`--game-dir DIR`, or write it in `~/.config/nativ64-launcher/config.toml`:

```toml
game_dir = "/path/to/game"
tree = "vk"                   # nativ64/target/<tree>/release/nativ64-run, a Native Vulkan candidate
# vkd3d_root = "~/.local/state/nativ64-launcher/vkd3d-native"
# vulkan_run = "/path/to/public-linux-native/vulkan-engine/nativ64/target/vk/release/nativ64-run"
# card_nvidia = "RTX 5090"    # part of each card's name (see "Graphics card")
# card_amd = "RX 9070"
# card_amd_pci = "0000:05:00.0"  # the AMD card's address, if the launcher does not find it
```

To add it to the desktop menu, run it once with `--install-desktop-entry`. That writes
`nativ64-launcher.desktop` into `~/.local/share/applications` (or
`$XDG_DATA_HOME/applications`).

The same actions work without the window:

| Option | What it does |
| --- | --- |
| `--print-env` | Prints the environment the next run gets (`-u VAR` lines are unset) |
| `--play` | Starts a run with the current settings and prints its folder |
| `--prepare` | Runs a prepare with the current settings, prints its lines and returns its exit code (`--pipelines used\|all\|none`, default `used`) |
| `--stop` | Sends SIGTERM to a prepare if one is up, else to the title of the run the launcher started (`--stop --kill`: SIGKILL) |
| `--history` | Lists past runs |
| `--zip-logs [RUN]` | Zips the logs of the newest run, or of the run folder you name, and `victory-settings.txt` into `<run>-logs.zip` in the state folder. Your home folder becomes `~` and your user name `user`. Pictures and saves stay out. It lists each file it added |
| `--check` | Runs `run-native.sh --check`, the import check, with the chosen engine's binary. It opens no window |
| `--engine larp\|vulkan` | Saves the graphics engine, as the Settings page does. Alone it only saves; with another option it saves first |
| `--card nvidia\|amd` | Saves the graphics card, in the same way |
| `--presets` | Lists the presets, yours and the built-in profiles. Each built-in is marked, with whether it has been played |
| `--load-preset NAME` | Loads a preset or built-in profile, as "Load" does. It comes before `--engine` and `--card`, so `--load-preset "larp NVIDIA" --card amd` works |

## Settings page

Each setting has a short description and a list of values. The default value is marked
"(default)". Settings marked "experiment" have not been tried in the world yet, or are
being measured one run at a time. You can also type into "Screen" the connector name of a
screen. The launcher saves it when you press Enter or leave the box.

Seven settings were added on 2026-11-30 after runs showed each of them acting with no fault.
Three are for sound: XMA voices, Opus decoding on its own thread, and thread priorities. Four
are for the picture: a view's first level, the texture queue served in turns, a descriptor
slot read again under its lock, and tables made again after a list is cut. All seven are off
by default. Each description names the run figure it rests on.

A change is saved as soon as you make it:

- `VICTORY_*` settings go into `~/.local/state/nativ64-launcher/victory-settings.txt`. The
  in-game F1 menu writes to the same file, so a change made in game shows in the launcher
  and the other way round. The launcher changes only the line of the setting you changed.
  Every other line stays as it is, including the F1 menu's `VICTORY_MENU_*` lines.
- Other settings (window mode, the glue's `NATIV64_*` switches, the vkd3d-proton build,
  captures, the hang watcher, the extra line) go into
  `~/.config/nativ64-launcher/settings.json`.

"Extra variables" takes any `VAR=value` words, and `-u VAR` to unset one. The launcher applies
them last. It always unsets `NATIV64_INPUT_SCRIPT` and `NATIV64_INPUT_SOCKET`, so a run
takes manual input only.

The box on the right lists what the next run will do differently from the defaults, and
where each difference comes from. "Back to defaults" resets every setting the launcher
knows and empties the extra line. It leaves lines it does not know in
`victory-settings.txt`, and those still show in the box.

Presets save the current settings under a name. "Load" puts them back. "Delete" removes
the preset. The launcher keeps presets in `~/.config/nativ64-launcher/presets.json`. The
list also holds the built-in profiles (see "Built-in profiles").

To add a setting, add one `[[switch]]` entry to `launcher/nativ64_launcher/switches.toml`.

## Graphics engine

"Graphics engine" is the first setting on the Settings page. It decides how the title's
Direct3D 12 calls reach the card. There are two choices.

- The larp base is the default. It is a later generation of the renderer, over
  vkd3d-proton. Its choice reads "Direct3D 12 over vkd3d-proton, larp base (experimental)".
  It sets `NATIV64_VICTORY_HOST=larp`, and the run gets `NATIV64_D3D12=larp`. It was first
  played on 2026-12-06. See "The larp base" below.
- Native Vulkan turns the calls into Vulkan directly, without vkd3d-proton. It sets
  `NATIV64_VICTORY_HOST=vulkan`, and the run gets `NATIV64_D3D12=victory`. It is
  experimental and has not yet shown a frame of this title.

The old base's Direct3D 12 engine, the default until 2026-12-06, has been removed. A saved
setting or a preset that still holds it now runs the larp base, and the box of differences
says so. An extra line that sets `NATIV64_VICTORY_HOST` to anything else stops the run with
an error.

From the command line, `--engine larp` or `--engine vulkan` saves the choice. The engine is
saved in presets and shows in the list of differences, like any other setting.

Only a `nativ64-run` built with the `direct-vulkan` feature has the native Vulkan engine.
Before a Native Vulkan run, the launcher runs `nativ64-run --renderer-hosts` on each place
below, in order, and uses the first binary that lists `vulkan`:

1. `vulkan_run` in `~/.config/nativ64-launcher/config.toml`
2. `nativ64/target/<tree>/release/nativ64-run`, with `tree` from `config.toml`
3. `nativ64/target/vk/release/nativ64-run`
4. `vk/nativ64/target/vk/release/nativ64-run`, beside the `nativ64` checkout

A `NATIV64_RUN` in the extra line replaces this list, and the launcher checks only that binary.
If no binary lists `vulkan`, the run does not start. The message names each place and why
it did not qualify. To build one, run this in `vk/nativ64`:

```
cargo --config crates/nativ64-victory/linux-direct-vulkan.toml build --offline --locked --release \
  -p nativ64-loader --bin nativ64-run --features victory-diagnostics,direct-vulkan --target-dir target/vk
```

The run's `run.env` names the engine and the binary in its header. The History page then
shows `NATIV64_VICTORY_HOST=vulkan` and the binary among the differences.

Native Vulkan has no prepare step. With it chosen, the Prepare button is off and a line on
the Prepare page says why. `--prepare` prints the same line and exits with 0.

Native Vulkan ignores some settings that only the removed engine honoured: hardware ray
tracing (`VICTORY_NATIVE_RT`), the ray tracing builder's size answers
(`VICTORY_BVH_SIZE_ANSWER`), and the two descriptor patches (`VICTORY_PORT_DESCRIPTORS`,
`VICTORY_PORT_COPIES`). The Settings page no longer offers them, but an older
`victory-settings.txt` can still set them. The title's own ray tracing (`VICTORY_BVH_BUILDER`)
has not been tried with this engine. When one of these is on, the box of differences and the
Run page show a warning, and `--play` prints one on standard error. The run still starts and
the setting stays as it is.

### The larp base

This engine is experimental. It runs its own binary,
`nativ64/target/larp/release/nativ64-run`, because the two bases cannot be in one binary.
Build it in the `nativ64` checkout with this command:

```
cargo --config crates/nativ64-larp/linux-native-larp.toml build --locked --offline --release \
  -p nativ64-loader --bin nativ64-run --features larp --target-dir target/larp
```

If the binary is missing, neither the run, the prepare nor the check starts, and the message
gives this command. A `NATIV64_RUN` in the extra line replaces the binary, as with Native
Vulkan.

It keeps its caches apart from the old base's, in
`~/.local/state/nativ64-launcher/larp-cache/`. The translated shaders, the pipelines,
vkd3d-proton's cache and the driver's cache (`nvidia-glcache`, or `mesa-cache` with the
AMD card) all go there. Prepare works with this engine (see "Prepare page").

The shader cache's key holds the card (`NATIV64_GPU`) and the translator's `LARP_*`
switches. The prepare gets the same values as the run. If you change one of them after a
prepare, the next run translates its shaders again.

The old base's `VICTORY_*` switches do not apply to this base, and none of its title
patches run. The larp base has hooks of its own in place of seven of them. It still reads a
few old names, from code it shares with the old base. These are the write watch's
`NATIV64_VICTORY_*` switches, `VICTORY_REFRESH_CHECK`, `VICTORY_DSP_CONVOLVE` and
`VICTORY_DSP_GAIN`. The launcher always unsets `VICTORY_XG_CONSOLE_DEFAULTS` for this base.
The box of differences and the Run page name each switch you set that the larp base
ignores, and `--play` prints the same lines on standard error. One more line counts the
switches of the played set and the defaults.

The larp base has switches of its own, named `LARP_*`. Examples are `LARP_UPSCALER` (off
unless set), `LARP_RESOLUTION` and `LARP_LOG`. Set them in the extra line. It keeps its own
settings in `~/.local/state/nativ64-launcher/larp-settings.ini` and writes that file with
its defaults at its first run. The launcher does not change that file.

In the game window, F9 shows or hides the performance overlay. F10 opens larp's settings
menu. The arrows, Enter, Escape and Tab drive it. The gamepad does not.

The Cheats setting (Gameplay group, off by default) adds a Cheats page at the end of that
menu. It restores health, moves the wanted level up or down, changes the weather, moves the
clock forward, spawns five vehicles and adds $10,000 or $1,000,000. Each row runs once when
you press Enter on it. With Cheats off there is no such page and the game's code stays as it is.
The menu does not mark the save as cheated. The money rows add real cash to the player's
inventory, and a save keeps it. Only the larp engine reads this setting. With Native Vulkan
the Run page says that it is ignored.

The larp base loads the vkd3d-proton build chosen on the Settings page, `prefix-diag2` by
default. The run's `run.env` names the engine and the binary in its header, and the run
folder keeps its `victory-world-` name.

## Graphics card

"Graphics card" comes right after the graphics engine. It decides which card runs the
title, for the run and for the prepare. NVIDIA is the default, and the card the play runs
have used. AMD, the Radeon with Mesa's radv driver, was played on 2026-12-01 with the
Direct3D 12 engine, since removed, and ray tracing off, on an older branch build. It has
never run with the Vulkan engine or the larp base. With AMD chosen, the box of
differences, the Run page and `run.env` say what has been played on it, and `--play`
prints the same line on standard error.

The launcher picks the card by giving `NATIV64_GPU` a part of the card's name. These parts
are "RTX 5090" for NVIDIA and "RX 9070" for AMD. On another computer, write the names in
`config.toml` as `card_nvidia` and `card_amd`. The name must be part of both the card's
Vulkan name and its name in `pci.ids`. "RX 9070" is, but "RX 9070 XT" is not, because
`pci.ids` writes "RX 9070/9070 XT". The setting's description shows the names in use. A
`NATIV64_GPU` in the extra line still wins.

Each card's driver keeps its shader cache in a folder of the title's own, inside the
engine's cache folder, `larp-cache` for the larp base and `victory-cache` for Native Vulkan.
NVIDIA's driver uses `nvidia-glcache`. The launcher names it in `__GL_SHADER_DISK_CACHE_PATH`, sets
`__GL_SHADER_DISK_CACHE_SIZE` to 16 GiB and `__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1`. Mesa's
driver uses `mesa-cache`. The launcher names it in `MESA_SHADER_CACHE_DIR` and sets
`MESA_SHADER_CACHE_MAX_SIZE=16G`. Mesa's own limit is 1 GB, and NVIDIA's cache of this
title already holds 1.2 GB.

With NVIDIA chosen, the run's environment is the same as before this setting existed. With
AMD the run gets what the runs of 2026-12-01 used, with both engines:

- `NATIV64_GPU` and `VICTORY_ADAPTER` name the card.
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
and on NVIDIA it drew red lines where floor and wing textures meet (runs oD0HWn, IbIdJt). Both
larp profiles set it. On the older path the stock builds take at most 1,000,000 views in a
heap, which is what the larp base asks for. Under "vkd3d-proton build", `prefix-bigheap` and
`prefix-v32-bigheap` take 2^22 views. They were made for the removed Direct3D 12 engine,
whose AMD runs faulted after about 50 seconds on the stock builds.

## Built-in profiles

The launcher comes with four named profiles, one for each engine and card: "larp NVIDIA",
"larp AMD", "Vulkan NVIDIA" and "Vulkan AMD". They are in the preset list, marked
"(built-in)", and `--presets` lists them too. "Load" works on them as on any preset, and
what they change shows in the box of differences. Each one's tooltip says what has run with
it.

- "Vulkan NVIDIA" and "Vulkan AMD" start from the "No ray tracing" values that the removed
  Direct3D 12 engine played with. Nothing in them is tuned for this engine, which has never
  drawn a title frame.
- "larp NVIDIA" and "larp AMD" keep every renderer switch at its default and carry only
  the console, window, sound, Smooth Motion and capture settings, plus a 60 fps cap
  (`LARP_FRAME_RATE=60`; the title's own cap on Series X is 30) and every pipeline kept in
  RAM (`LARP_KEEP_ALL=1`, about 11 GB), so a first draw does not remake its pipeline. Both
  show larp's frame-rate panel from the start (`LARP_PERF_OVERLAY=1`; F9 hides it) and turn
  vkd3d-proton's descriptor heap off. "larp AMD" leaves Smooth Motion off. "larp NVIDIA"
  played 13 minutes on 2026-12-06 at the 30 cap, with a dark picture, red lines where
  surfaces meet and hitches. "larp AMD" has not been played.

So only "larp NVIDIA" has been played. The two profiles of the removed Direct3D 12 engine,
"D3D12 NVIDIA" and "D3D12 AMD", went with it. A preset of yours with one of those names
stays in the list as yours.

A built-in profile cannot be deleted or changed from the launcher. If you save a preset
under a built-in's name, your preset takes its place in the list. Delete yours and the
built-in comes back.

The profiles are in `launcher/nativ64_launcher/profiles.toml`. Each lists only the values
that differ from the defaults, plus an extra line, and can start from another profile or
from a preset of yours. A comment above each value or group of values says where it comes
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
With the larp base, when its binary has not been prepared since it was built, the page says
so at the top, under the engine's warnings. With Native Vulkan chosen, the top of the page
names that engine and its warnings instead. With the AMD card it says that no engine has
been played on that card.

**Stop** sends SIGTERM to the `nativ64-run` of that run only. After that, the button reads
"Kill (SIGKILL)", and a second click kills the run. The launcher never signals a process it
did not start.

**Check** runs `run-native.sh --check` without a display, with the chosen engine's binary,
and shows the result on the Run page. With Native Vulkan it first finds the binary as a run
does.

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
NATIV64_D3D12=larp NATIV64_GPU="RTX 5090" nativ64/target/larp/release/nativ64-run --prepare --pipelines none
```

Native Vulkan has no prepare. The old base's Direct3D 12 engine had one that also made its
host pipelines; it went with that engine.

## History page

Each run folder with a `title.log` is one row, newest first. The columns are: start time,
length, exit code, median frame rate in the front end and in the world, the world's
minimum and quartiles, whether a save was written, and what differed from the defaults.

A world frame is a frame-rate line with more than 500 draws. The front end is every
frame-rate line before the first world frame. "unknown" in the last column means the folder
has no `run.env`. Runs started by the old `play-run.sh` script, removed with the Direct3D 12
engine, have that script's older `run.env` format, which the page also reads.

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
| `~/.local/state/nativ64-launcher/victory-settings.txt` | `VICTORY_*` settings, shared with the F1 menu |
| `~/.config/nativ64-launcher/settings.json` | The launcher's other settings |
| `~/.config/nativ64-launcher/presets.json` | Presets |
| `~/.config/nativ64-launcher/config.toml` | Optional: game folder, a host build for Native Vulkan, vkd3d-proton folder, Native Vulkan binary, card names, the AMD card's address |
| `~/.local/state/nativ64-launcher/victory-world-*/` | One folder per run |
| `~/.local/state/nativ64-launcher/launcher/` | The current run, the current prepare and its log (`prepare.log`, the one before in `prepare.log.1`), and the history cache |
| `~/.local/state/nativ64-launcher/larp-cache/` | The larp base's caches, the driver's cache (`nvidia-glcache` or `mesa-cache`); `prepare.lock`, `prepare-stamp.txt` and `prepare-card.txt` |
| `~/.local/state/nativ64-launcher/victory-cache/` | The same for Native Vulkan, which has no prepare |
| `~/.local/state/nativ64-launcher/larp-settings.ini` | The larp base's own settings |
| `~/.local/share/nativ64/backups/` | Save backups |

## Tests

```
cd nativ64/launcher
QT_QPA_PLATFORM=offscreen python3 -m unittest discover -s tests
```

The tests never start the title or a real prepare. They use a fake run command, a fake
prepare program, fake binaries and temporary home folders.
