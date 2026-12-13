# nativ64 launcher — Flutter front-end

This is the **Material 3 front-end** of the nativ64 launcher. It is a Flutter/Dart
application that renders the launcher's window with a proper MD3 design (tonal palette,
no neon, spring page transitions, dense Surface Container cards) and drives the
**existing Python backend** through its command-line interface.

## Architecture

```
Flutter GUI (this directory)   ──subprocess──▶   nativ64-launcher (Python backend)
  lib/main.dart  (pages, MD3 UI, navigation)         nativ64/launcher/nativ64_launcher/
  lib/theme.dart (MD3 tonal palette)                  cli.py        (actions + --state-json)
  lib/backend.dart (subprocess bridge)                 state.py      (read-only JSON snapshot)
```

- **The backend is unchanged.** All state and actions live in `nativ64/launcher/`.
  The Flutter app only reads a JSON snapshot (`--state-json`) and forwards actions
  (`--play`, `--prepare`, `--stop`, `--check`, `--card`, `--controller`, …).
- `state.py` is a read-only bridge: it serializes the current settings, detected
  hardware, presets, VRAM estimate, current run, history and prepare status. It does
  not change any backend logic.

## Requirements

- **Flutter SDK 3.16+** with Linux desktop support enabled:
  ```bash
  flutter config --enable-linux-desktop
  ```
- The **Python backend** built in the checkout (`./build.sh` in the repo root), and
  the `nativ64-launcher` script at `nativ64/launcher/nativ64-launcher`.
- PySide6 is **not** needed by the Flutter front-end; the backend CLI runs without it
  for `--state-json` and all the action flags.

## Build

```bash
cd flutter-launcher
flutter pub get
flutter run            # for development
# or a release build:
flutter build linux --release
```

The built binary lands in `build/linux/x64/release/bundle/`.

## Running against a source build

The bridge resolves the launcher script from the `NATIV64_LAUNCHER_SCRIPT` environment
variable (set by the repo's `run.sh` / the AppImage) or, by default, the script at
`nativ64/launcher/nativ64-launcher` relative to the checkout root. Python is found
through `NATIV64_PYTHON` or `python3`. So from the checkout root:

```bash
NATIV64_LAUNCHER_SCRIPT="$PWD/nativ64/launcher/nativ64-launcher" \
NATIV64_PYTHON="$PWD/build/stage/runtime/bin/python3" \
  flutter run -d linux
```

## Design

- **MD3 tonal palette** (`lib/theme.dart`): one primary in tonal steps, Surface
  Containers that lift above the deepest background. **No neon, no gradient glows.**
- **Dense matte cards** with MD3 shape tokens (large 28px radius), hairline outlines.
- **Spring page transitions** (`AnimatedSwitcher` with `Curves.elasticOut`) on the
  navigation rail — content settles, not cuts.
- **NavigationBar** (MD3) for page selection; pages are `Play`, `Graphics`, `Wrapper`,
  `Settings`, `Prepare`, `History`.
