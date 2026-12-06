# nativ64: the host API library

`crates/nativ64` reimplements, natively on Linux x86_64, the Windows host APIs the title's
binaries import (kernel32, `api-ms-win-core-*`, `api-ms-win-crt-*`, ...). It does not depend on
the compatibility layer ("base") that loads the game: VIctory today, possibly others later.

## Layout

- One Rust module per Windows module, named like `tools/import_map.py` normalizes it
  (lowercase, no `.dll`, API-set version suffix dropped, `-` becomes `_`):
  `api-ms-win-core-synch` -> `src/api_ms_win_core_synch.rs`.
- `src/handles.rs` (not a Windows module): the process-wide handle table and the kernel objects
  in it (events, mutexes, semaphores), the wait engine and the named-object namespace; the
  exports that use it are declared in `api_ms_win_core_synch.rs` and `api_ms_win_core_handle.rs`.
- `src/registry.rs`: `Export { module, name, addr, status }`, `Status::{Native, Stub}`,
  `lookup(module, name)`, `normalize_module`, and the C function `nativ64_lookup`.
- `src/lib.rs`: `TABLES` lists each module's `EXPORTS`; `exports()` iterates them all.
- `src/bin/nativ64-status.rs`: prints the status file for the import map
  (see "Library view" in `import-map.md`).

## Adding a function

Declare it in the module file with the `win32!` macro; the declaration is also the
registration. The macro registers each function under the API-set name and under its
`kernel32` forwarder.

```rust
win32! {
    module "api-ms-win-core-synch" => "kernel32";
    Native fn Sleep(milliseconds: u32) { /* ... */ }
}
```

Use `Stub` for a function that exists but does nothing useful yet. For a new module, create
the file and add its `EXPORTS` to `TABLES`. Write a unit test that calls through the win64
function. Then check the new tab of the map.

## COM objects (`src/com.rs`)

Host objects the title calls through vtables (GameInput, the game runtime, D3D12) share one
toolkit. `Guid` is the Windows layout; `ComObject<V, T>` is `#[repr(C)]`: vtable pointer first,
then an atomic reference count, the IIDs it answers to and the payload `T`
(`ComObject::create(&VTBL, &IIDS, data)` returns a raw pointer with count 1). `IUnknownVtbl<V, T>`
provides `QueryInterface` (IUnknown and the listed IIDs; `E_NOINTERFACE`, `E_POINTER` for NULL
`out` or IID, `out` always cleared), `AddRef`, and `Release` (frees the object at zero).
To declare an interface: a `#[repr(C)]` vtable struct whose first field is `IUnknownVtbl<V, T>`
(initialised with `IUnknownVtbl::new()`), then one `unsafe extern "win64" fn(*mut ComObject<V, T>, ..)`
per method in published order; fill a `static`. Tests call through the vtable
(`gameinput.rs` is the model). Interfaces that inherit another's methods repeat them first in
their own vtable struct.

The game runtime (`xgameruntime.rs`) serves its APIs from `QueryApiImpl(api, iid)`: the system
API, the user provider (`xuser.rs`: one offline local user "Player", signed in, every privilege)
and the task queue / async provider (`xasync.rs`: queues with manual, thread-pool, serialized and
immediate ports, async blocks completed through the block's queue; the minimum the user path
needs). Their objects are `Table<N>`s of untyped slots built with `table!`; a slot with no method
is `slot_trap::<AREA, SLOT>`, which logs the area and slot (and the function's name, when the
slot order gives it) once and answers `E_NOTIMPL`. The task queue provider also runs `XAsyncRun`
(the title's work on the block's work port, completing with its HRESULT) and queue monitors. Every
other API is refused and logged.

`GameInput.dll` is imported by ordinal: `src/gameinput.rs` has an `ORDINALS` table like
`ws2_32`, wired in `lookup_ordinal`. It exposes an `IGameInput` with one virtual gamepad (always
connected; device callbacks enumerate it, readings answer `GetGamepadState`). Buttons come from
`NATIV64_INPUT_SCRIPT` (`<mask hex>@<seconds>[+<duration>]`, comma separated, seconds from the
first reading query, default hold 0.3 s: `4@25,4@35` presses A twice) and from
`gameinput::set_keyboard_buttons`, which the Wayland window backend calls from its keyboard
events (OR-ed with the script). Keys are raw evdev codes, i.e. physical positions of a QWERTY
layout (the keymap is ignored); key repeat is ignored and focus loss releases everything.
Enter / Space = A; Escape / Backspace = B; X = X; Y = Y; arrows = dpad; Tab = View; M = Menu;
Q / E = left / right shoulder (0x400 / 0x800). A connected Xbox-compatible `/dev/input/js0`
adds its buttons, both sticks and triggers to the same reading. The host uses the kernel's axis
and button maps and retries if the pad disconnects.

The keyboard and mouse also drive the sticks and triggers, for a machine whose js0 is silent
(Steam's virtual pad while Steam turns the real controller into keys and mouse). W / A / S / D
are the left stick at full deflection, diagonals on the unit circle. Left Shift is the left
stick click, C the right stick click, F the left trigger, R the right trigger. A left click in
the window captures the mouse: the compositor locks the pointer, mouse motion becomes the right
stick, the left button is the right trigger, the right button the left trigger and the middle
button the right stick click. The click that captures presses nothing. F10 releases the mouse,
and so does focus loss. Uncaptured, the mouse does nothing to the title. The right stick follows
mouse speed: 1000 unaccelerated units per second is full deflection, times
`NATIV64_MOUSE_SENSITIVITY` (default 1), and the stick falls back to zero with a 60 ms time
constant once the mouse stops, measured on the clock, so a given mouse movement turns the camera
by the same amount at any frame rate. The window backend hands these values to
`gameinput::set_keyboard_axes` and `gameinput::add_mouse_motion`; each axis is the sum of js0
and keyboard/mouse, clamped to its range. Mouse capture needs the compositor's
`zwp_relative_pointer_manager_v1` and `zwp_pointer_constraints_v1`; without them the log says so
and only the keys work. `NATIV64_KBM=0` turns all of this off and keeps the button keys above.
`NATIV64_PAD=off` leaves js0 unread, for a controller that reports a stick pushed while nobody
touches it. The log names a pad that connects with a stick more than half its throw from the
centre.
The log shows `nativ64: gamepad keyboard/mouse axes in use` the first time a reading carries such
a value, and `nativ64: gamepad mouse look on` / `off (<reason>)` at each capture and release.

Switches from the larp fork's input, all off by default (`src/gameinput/bindings.rs`):
`NATIV64_CONTROLS=pc` swaps the key map above for larp's PC map (Shift A, Space X, R and
Backspace B, F Y, E d-pad right, Tab LB, Q RB, Ctrl L3, C R3, V View, Escape / P / M Menu,
arrows and 1 to 4 the d-pad, W/A/S/D the left stick, I/J/K/L the right stick, Z / X the
triggers); with the mouse captured, the side buttons are LB and RB and each wheel notch taps the
d-pad, left away from the player and right toward (70 ms pressed, 70 ms released, in order).
`NATIV64_CONTROLS_INI=<file>` rebinds it in larp's `controls.ini` format (and turns it on).
`NATIV64_MOUSE_DEADZONE=0.24` lifts the mouse stick over a deadzone of that radius,
`lift + (1 - lift) * min(len, 1)` with the direction kept, and drops it to zero 40 ms after the
last motion. `NATIV64_MOUSE_INVERT_Y=1` and `NATIV64_WHEEL_INVERT=1` turn the mouse's y and the
wheel around.
`NATIV64_RUMBLE=1` (off by default, and never with `NATIV64_PAD=off`) sends the title's
`SetRumbleState` motor levels to the pad as kernel force feedback: one `FF_RUMBLE` effect on
the event node of js0, set from a thread of ours (`src/gameinput/rumble.rs`). A pad without
force feedback or a node that cannot be opened for writing is one log line. A DualSense's
light bar (`NATIV64_DS_LIGHTBAR=RRGGBB`) and adaptive triggers (asked for by a title's patches)
go to its `/dev/hidraw*` node in Sony's output report, without the motor flags
(`src/gameinput/playstation.rs`).
A title's patches can turn on Darner's mouse and keyboard (`src/gameinput/mnk.rs`): the keys
and mouse buttons held then make the keyboard's share of each reading by Darner's table and
`bindings.ini`, the mouse buttons by the player's seat, and mouse motion goes to the title's
camera instead of the stick; the window lets the mouse go while the title shows a menu and
takes it back after.
Reading callbacks are stored and never fire.

## Windowing (`src/windowing.rs`)

`ext-ms-win-rtcore-ntuser-{window,window-ansi,message,message-ansi}` (also exported under
`user32`) share `windowing.rs`: class registry (atoms from `0xC000`, case-insensitive names,
`ERROR_CLASS_ALREADY_EXISTS` / `ERROR_INVALID_PARAMETER`), window table (HWNDs from `0x10000`,
distinct from kernel handles) and one message queue per thread. `CreateWindowExA` calls the
class procedure synchronously: `WM_NCCREATE` (FALSE aborts, NULL), `WM_CREATE` (-1 aborts), then
`WM_SIZE`, `WM_MOVE`, and `ShowWindow` for `WS_VISIBLE`. `ShowWindow` sends `WM_SHOWWINDOW`,
`WM_SIZE`, `WM_ACTIVATE`. `PeekMessageA` never blocks (hwnd / range filters, `PM_REMOVE`).
`DefWindowProcA`: `WM_NCCREATE` -> TRUE, `WM_CLOSE` -> destroy (`WM_DESTROY`, `WM_NCDESTROY`).
Skipped: `WM_GETMINMAXINFO`, `WM_NCCALCSIZE`, `WM_WINDOWPOSCHANGING/CHANGED`, non-client area,
focus chains, paint/timer, sent messages, `W` variants, `WM_CHAR` from `TranslateMessage`.
The host seam is the `WindowBackend` trait (`on_create`, `on_show`, `on_destroy`,
`poll_events`); only `HeadlessBackend` exists, the Wayland/X11 Vulkan surface comes later.

## File paths (rule for the file APIs)

`\` maps to `/`; a drive prefix (`G:`) is dropped. Reads search a list of directories: the package
root (the exe's directory) first, then the extra directories set with
`nativ64::paths::set_extra_package_dirs` (`nativ64-run --data DIR`, repeatable), then those of the
environment variable `NATIV64_PACKAGE_DIRS` (colon-separated, empty entries ignored). The first
directory where the path exists wins (each component is matched ignoring case when the exact name
is missing); when none has it, the package-root mapping is returned. A path starting with `/` as
written is a host path. The package directories are never written: writes go to
`$XDG_DATA_HOME/nativ64/<exe stem>` (default `~/.local/share`). `nativ64::paths` implements the
read side (`map_read_path`, `package_dirs`), plus `package_root` and `write_dir`.

Guest DLLs the base mapped are registered with `nativ64::process::register_module` (name, base,
export lookup): `GetModuleHandle*` returns their real base and `GetProcAddress` resolves their
exports.

## ABI rules

- Every export is `unsafe extern "win64"`: the Windows x64 convention, whatever the host's.
- Use Windows sizes: `DWORD` = `u32`, `BOOL` = `i32`, `LONG` = `i32` (never `i64`; Linux
  `long` is 64-bit), `LONGLONG` = `i64`, `HANDLE` = pointer-sized.
- Strings are UTF-16 (`u16`) for `W` functions; `A` functions take the ANSI code page.
- Failures return the documented value and set the error with `set_last_error` (read back by
  `GetLastError`, thread-local), e.g. `ERROR_NOACCESS` (998) for a bad pointer.
- Never unwind across the boundary: no panics in exports.

## Base adapters

A base plugs in through a thin adapter. It must:

1. For each import `module!function` (or ordinal) of the loaded binaries, call
   `nativ64_lookup(module, name)` (C) or `nativ64::lookup` (Rust). Module names may be given
   as in the import table; the library normalizes them.
2. Patch the returned address into the import thunk. NULL means "not implemented here":
   the base falls back to its own implementation or traps.
3. Call the functions with the win64 convention (on Linux, the base's thunk or JIT must
   handle the switch from System V).
4. Own what the library does not: loading PE images, TLS setup, and anything outside the
   Windows host APIs (Direct3D, GPU).

### Main module

A base that loads the main image tells the library where it is, once, after mapping and before
running the entry point: Rust `nativ64::process::set_main_module(base, path)` (`path` is UTF-8,
the file's path as the base knows it). `GetModuleHandle(NULL)`, `GetModuleFileName(NULL, ...)`
and `GetModuleHandle(<exe name>)` read it. Without it they fail with `ERROR_MOD_NOT_FOUND`.
The library gives host modules (kernel32, `api-ms-win-*`, ...) synthetic handles for
`LoadLibraryEx`/`GetProcAddress`; other DLLs are not found.
