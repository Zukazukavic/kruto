# Direct Vulkan host

A dual-host nativ64-run can execute a generated console draw, sample its render target in a dependent dispatch, copy the result through a pitched footprint and present it. The test changes the descriptor, root data and render state and checks the resulting bytes. The direct renderer can also composite two display planes. Gameplay, frame time and presentation on a real Wayland compositor remain unverified.

## Ownership

This is route A. VIctory supplies the console object layouts, PSO stream parser, root parameters, descriptor record registry, texture layout and GFX10 frontend. The direct device installs its own list and queue methods before any PC D3D allocation. The loader gives it exclusive ownership of the d3d12_xs and xg_xs graphics modules. A generated client uses the normal loader import resolver. A separate test intercepts PC D3D12 device and serializer calls. The direct client still produces the expected output. The reference process reaches the interception at device creation.

One worker owns the Vulkan queue. Each logical console queue retains its submission order. Execute takes physical leases and freezes the consumed descriptor records before returning. A wait leaves other queues free to submit. A monotonic Vulkan timeline orders object retirement and CPU publication. Guest fence values can decrease. A frame token associates pending work on other logical queues with a present. The tests distinguish an untagged blue frame from a tagged present that must wait for red. Device queries return through the same console adapter and output model as the reference renderer.

Eligible XMem buffers import an aligned mapping of their physical file. A freed slot stays allocated until the last lease ends. Its former guest VA can immediately name different memory. A refused import, a fragmented file or a private allocation takes the staged path for that buffer. A read-only file handle deliberately fails the writable shared mapping needed for import. Two writes through another handle reach GPU readback through the staged buffer. GPU writes reach the retained backing before its console fence signals. Heap and committed resources retain their allocation. Private writeback checks the allocation generation. Tests cover remap, ordinary release, split reservations and overlapping resource objects.

Import removes the host refresh copy for those buffers. Images still need upload and layout conversion. A submission reuses an image after its first backing read until an overlapping write requires a refresh. Table slots are reread on use because ordinary CPU writes can change them. Translation of an unchanged record and identical immutable descriptor sets can be reused. The reference renderer’s write-watch sweep is outside this path. The console write-watch API retains its own semantics.

## Shader and image contract

VIctory emits DXIL. The standalone dxil-spirv C API translates it into SPIR-V with explicit remapping. Compute uses set 0. Vertex and fragment stages have independent sets 0 and 1. Binding 0 holds the raw buffer array. Root descriptors use 1 + slot. Bindings 257 and 258 hold sampled images and samplers. Binding 259 holds a spilled or graphics-stage user-data bank. Immediate samplers have immutable bindings starting at 300. Small compute banks use push constants. A future direct SPIR-V emitter can keep this interface.

Tables in title memory use 32-byte view slots and 16-byte sampler slots. A shader can use a static table offset or an index proved to come from a root constant within a declared range. Buffer view windows preserve the exact byte zero. For supported GLOBAL instructions, the shader’s SSA proves each guest page from root constants. The program may branch and loop. The queue binds an immutable page directory and checks GPU fault feedback. This path accepts aligned accesses contained in one leased page below the frontend’s 128 GiB directory limit. An access that may not run binds its page only when the constants name one. GPU-derived pointer chains still require a residency and fault policy.

GFX10 analysis and DXIL emission run once per interned shader at PSO creation. The compiler worker converts DXIL and creates compute and graphics pipelines. The queue can accept work while that worker is blocked. Driver-cache writers lock, merge and atomically replace the file. Converted modules and their binding reflection are separately checksummed and keyed by the DXIL, binding options, bridge and loaded converter. A two-process test reuses both programs, damages one cache entry, and checks the executed outputs after repair.

VIctory’s layout describes the image data planes. For single-sample XOR layouts, the integration checks plane and mip agreement before using nativ64-gpu’s AMD addrlib equations for the selected console. CPU XG copies use the same configuration. Both checked-in addressers lack multisample byte equations. A live unresolved MSAA target must have a proved clear-to-discard lifetime. Resolve produces an ordinary readable image. Omitting discard rejects the batch before execution.

Wayland and offscreen presentation share a composed image. The Device11 two-plane path samples the scene and premultiplied interface plane with linear filtering. Wayland blits to an acquired swapchain image and recreates the chain after a size change. Diagnostic presentation reads that image back before releasing it to the compositor when the surface advertises transfer source. The output lease keeps handles valid through presentation. Window events can run while a present is held. Destruction waits for the lease and detaches the swapchain first.

The implementation and synthetic client are GPL in the renderer or nativ64-victory. The standalone converter has `LICENSE.MIT`. The dual-host executable links the reference libraries so it can start either host. Its separate Vulkan-only test ELF lists libdxil-spirv-c-shared.so.2 and has no D3D12 or vkd3d dependency. The neutral allocation, window and loader hooks and the launcher retain their nativ64 licences. Existing AMD table provenance is in nativ64’s THIRD_PARTY.md. New fixtures identify their VIctory source.

## Status

Current GPU results below are from llvmpipe, Mesa 26.3.1-arch3.5, Vulkan 1.4.363. CPU and Qt tests run on Linux. The process probes return 77 for a skip. The suite summaries keep skips out of their pass counts. Each host workload checks a changed input against bytes, pixels or a fence. Unknown list methods poison the queue and prevent a partial frame from presenting.

| Stage | State | Proof and boundary |
|---|---|---|
| 0. Design | Done | `console-single-owner`, `console-export-ownership` and `direct_d3d12_boundary` check the actual process boundary. |
| 1. Host core | Partial | `staged_copy_and_guest_fence`, `import_sees_both_aliases_after_va_reuse`, `placed_fallback_tracks_the_original_file`, `console-memory-order` and three lifetime tests pass. The opaque-cache overlap test needs a driver that exports entries. |
| 2. Shaders and compute | Partial | `console-root-bindings`, `console-raw-address`, `spilled_root_uses_uniform_buffer`, `root_cbv_and_uav_change_the_result` and `broadcast_reads_the_first_active_lane`. The compiler-gate case verifies that Execute returns with PSOs still pending. `overlapping_module_writers` verifies cache reuse and repair. |
| 3. Resources, descriptors and images | Partial | `console-placed-heap`, the held and fragmented process cases, `console-xg-copies` and the `console-image-*` readbacks. They cover CPU edits, BC1 through BC7, packed RGB, half float, depth/stencil, mips, arrays, cube faces, 3D slices and channel swizzles. Persistent multisample bytes, arbitrary bindless indexing and general storage-image binding remain open. |
| 4. Graphics | Partial | 40 `console_stream_*` checks enter CreatePipelineState at device slot 86. All pixel cases draw through that same console device and read back a pitched copy. They cover depth and stencil writes, compares and masks, depth bounds, logic ops, per-target blending, MSAA, strip restart, compact vertex formats and primitive expansion. The console process also draws indirectly. An additional process comparison checks six full MRT and depth readbacks. Conservative rasterization uses `VK_EXT_conservative_rasterization` (2026-12-06). Mesh, tessellation, forced sample counts and antialiased lines remain open. |
| 5. Process and presentation | Partial | `console-frame-token-order`, `console-two-planes`, `composed_frame_matches_output_blit` and the overlay test pass. The overlay’s refusal digit changes from 0 to 2. A separate void list refusal blocks the next present. Both Wayland resize/readback cases require a compositor. |
| 6. Differential | Partial | Each selected client runs in a separate process. Integer results compare exactly. Pixel and floating-point comparisons use format-specific thresholds. The current reference device cannot be created in the sandbox. |
| 7. Launcher | Done | 68 Qt tests pass after the merge of 2026-11-30 (66 before it). `test_graphics_host_round_trip_leaves_default_environment_intact` and `test_only_a_dual_host_loader_advertises_vulkan` exercise the switch. Both the production and diagnostic binaries advertise the two hosts. |

The owner ran the earlier checkpoint, renderer c21c250 and nativ64 7ac3ab9, on real GPUs.

| Checkpoint driver | Passed | Failed | Skipped | Observation |
|---|---:|---:|---:|---|
| GeForce RTX 5090, NVIDIA 620.73.04 | 10 | 0 | 0 | Both D3D12 comparisons matched. The memfd alias and VA-reuse test passed. Only `non-compute-stage = 2` was counted. |
| Integrated Radeon, RADV RAPHAEL_MENDOCINO, Mesa 26.3.1 | 9 | 0 | 1 | Both comparisons matched. The explicit memfd import skipped with `host-import-pointer`. |

## Build and verify

Start in `vk/`. Select the ICD and a case-insensitive device-name substring. The script sets the same filter for vkd3d, builds dxil-spirv locally, uses offline locked Cargo builds and limits heavy commands to nice 19 and eight build jobs. It only invokes generated clients. It enables `VICTORY_VK_VALIDATE=1` to run spirv-val on translated modules. CMake, Ninja, glslc, spirv-val and a C/C++ toolchain are required.

```sh
export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
export VICTORY_VK_DEVICE=llvmpipe
bash nativ64/scripts/test-direct-vulkan.sh
bash nativ64/scripts/test-direct-vulkan.sh --wayland
bash victory-native/crates/victory-vulkan/test-host.sh
VICTORY_VK_DEVICE=missing-device-negative-control bash victory-native/crates/victory-vulkan/test-host.sh --compare
```

On the 5090 use `nvidia_icd.json` and `RTX 5090`. On the Radeon use `radeon_icd.json` and `RADV RAPHAEL_MENDOCINO`. Run the same first command on both adapters. Run the Wayland command from the intended graphical login with its existing WAYLAND_DISPLAY and XDG_RUNTIME_DIR. It opens synthetic nativ64 windows and checks two extents, the presented pixels and the swapchain recreation count. A surface that cannot supply readback reports a skip. The sandbox has no display and denies binding a compositor socket. The resize probe changes the content buffer extent on the same Wayland surface. A compositor-initiated top-level resize remains a manual hardware check.

| Suite | Checkpoint on llvmpipe | Current passed / failed / skipped |
|---|---|---|
| Vulkan host with comparisons | 8 / 0 / 2 | 20 / 0 / 3. Two reference-device skips and one opaque driver-cache skip. |
| Console PSO stream | Absent | 40 / 0 / 0 |
| Loader process and comparison cases | Absent | 47 / 0 / 25. Each skipped comparison requires the reference D3D12 device. |
| Allocation and window lifetime | Absent | 4 / 0 / 0 |
| Real Wayland surface | Absent | 0 / 0 / 2 |
| Standalone Vulkan-only core | 8 / 0 / 0 | 20 / 0 / 1 |
| Missing-device control, core with comparisons | 0 / 0 / 10 | 0 / 0 / 23 |

The fragmented held-queue test staged one buffer, made six image backing reads and reused the loaded image twelve times within submissions. It read twelve descriptor records and decoded eight. The contiguous held case used zero staged buffers on llvmpipe. These are workload counters. There is no retail frame-rate measurement.

The legacy sandbox baseline and final runs have identical failing test names. Cargo reported 868 OK, 36 failed and 48 ignored across the three renderer crates. Ten victory-gpu and 41 victory-shader OK cases explicitly skipped some or all intended checks. Counting those as skips gives 817 other OK, 36 failed and 99 skipped or ignored in each run. The reference glue remains 66 / 0 / 5. The neutral loader suites went from 507 / 2 / 3 to 509 / 2 / 3 with the new reservation and output-lease tests. The two failures are GameInput’s denied operation and the loader’s string peek. The extra nativ64-gpu suite went from 437 / 4 / 3 at the clean checkpoint to 439 / 4 / 3. The same four legacy typed-descriptor tests failed. Qt went from 64 / 0 / 0 to 66 / 0 / 0. One intermediate run failed the existing Prepare-page status/stamp timing check. The same assertion failed on an isolated checkout of 7ac3ab9.

`NATIV64_D3D12=victory` still selects VIctory. With `NATIV64_VICTORY_HOST` unset or `d3d12`, the process uses the reference host. `vulkan` selects the direct host. The launcher’s default leaves the variable absent. Its explicit Vulkan choice checks the configured binary’s `--renderer-hosts` output. Point its existing `tree` setting to `vk` for this checkout. The acceptance script leaves the diagnostic dual-host binary in `nativ64/target/vk/release/nativ64-run`. After the converter build, a production build uses the following command.

```sh
(cd nativ64 && nice -n 19 cargo --config crates/nativ64-victory/linux-direct-vulkan.toml \
  build --locked --offline --release -j 8 -p nativ64-loader --bin nativ64-run \
  --features victory-diagnostics,direct-vulkan --target-dir target/vk)
nativ64/target/vk/release/nativ64-run --renderer-hosts
```

The full counter catalogue and file-by-file merge inventory accompany this report. [Refusal counters](direct-vulkan-refusals.md) · [Changed files](direct-vulkan-files.md)

## Legacy regression commands

From vk/, after the converter build above, the following selects writable caches and runs the original suites. Use the same ICD and VICTORY_VK_DEVICE as the host tests.

```sh
unset NATIV64_VICTORY_HOST NATIV64_D3D12 WAYLAND_DISPLAY DISPLAY
export NATIV64_AUDIO=null
export VKD3D_FILTER_DEVICE_NAME="$VICTORY_VK_DEVICE"
export VKD3D_SHADER_CACHE_PATH="$PWD/victory-native/target-vk/vkd3d-cache"
export VICTORY_DXIL_SPIRV_BUILD="$PWD/victory-native/target-vk/dxil-spirv"
export VICTORY_DXIL_SPIRV_SOURCE=$HOME/.local/state/nativ64-launcher/vkd3d-native/src-diag2/subprojects/dxil-spirv
export LD_LIBRARY_PATH="$VICTORY_DXIL_SPIRV_BUILD${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
(cd victory-native && nice -n 19 cargo --config linux-native.toml test --offline --locked -j 8 \
  --no-fail-fast -p victory-gpu -p victory-shader -p win32-linux --features victory-gpu/diagnostics \
  --target-dir target-vk -- --show-output)
(cd victory-native && nice -n 19 cargo --config linux-native.toml test --offline --locked -j 8 \
  -p victory-gpu --lib --features diagnostics,direct-vulkan --target-dir target-vk -- --show-output)
(cd nativ64 && nice -n 19 cargo --config crates/nativ64-victory/linux-direct-vulkan.toml test \
  --offline --locked --release -j 8 -p nativ64-victory --tests --target-dir target/vk)
(cd nativ64 && nice -n 19 cargo test --offline --locked -j 8 --no-fail-fast \
  -p nativ64 -p nativ64-loader --target-dir target/vk -- --test-threads=1)
(cd nativ64 && nice -n 19 cargo test --offline --locked -j 8 -p nativ64-gpu --lib \
  --target-dir target/vk -- --test-threads=1)
(cd nativ64/launcher && QT_QPA_PLATFORM=offscreen PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests)
```

## Hardware results, 2026-11-29

`nativ64/scripts/test-direct-vulkan.sh` and its `--wayland` form, run by the orchestrator
on both cards. The sandbox that wrote the code had llvmpipe only. The first hardware run
(2026-11-28) had 19 failing process tests on the RTX 5090 and one failing host test on
RADV; what follows is after the fixes listed below.

| Suite | RTX 5090 (driver 620.73.04) | RADV RAPHAEL_MENDOCINO |
|---|---|---|
| Vulkan host with comparisons | 23 passed | 21 passed, 2 skipped |
| Console PSO stream | 40 passed | 37 passed, 3 skipped |
| Process tests | 64 passed, 8 skipped | 63 passed, 9 skipped |
| Wayland surface (KWin) | 2 passed | 2 passed |
| Launcher | 66 passed | 66 passed |

No test fails. What is skipped, and why:

- **Eight comparisons, on both cards: the reference host cannot run the workload**, so
  there is nothing to compare with. The direct host passes its own check in each. The
  script prints the reason: no texture-to-buffer copy to a corner other than the
  footprint's (the plain comparison and `--msaa`, which also needs command-list method 55);
  indirect execution needs the DirectX Shader Compiler library, which is not installed;
  bytes the CPU writes into a depth texture (`depth`, `d16`, `d24s8`, `d32s8`) or into a
  render target's XOR-addressed memory (`xor`) are not uploaded. The game asks the
  reference host for none of these. `compare_hosts.py` skips only when the reference
  prints the line of a known gap; any other reference failure is a failure.
- **RADV has no `D24_UNORM_S8_UINT`.** The host refuses the format (`image-format-usage`)
  and has no substitute through 32-bit float depth yet. This skips half of
  `depth_stencil_plane_views`, three stencil stream cases and the `d24s8` view. A game
  that uses the format would not draw on an AMD card with this host.
- RADV refuses the import of a memfd mapping (`host-import-pointer`), as before; buffers
  are staged, and the Wayland tests pass that way.

What the first run found, and the fixes:

1. **The process died with SIGSEGV at exit** (eight self-tests on NVIDIA). The host lives
   for the whole process, and NVIDIA's driver tears itself down from an exit handler while
   the pipeline worker is still compiling in it. `victory_vulkan::exit` now holds host
   threads out of the driver once the exit starts and waits for the work in hand.
2. **An alpha of one half read 127 where the tests wanted 128.** The client allowed one
   step of an 8-bit target but compared in `f32`, where the step came out a hair larger.
   The tolerance is now a step and a half.
3. **The client's graphics PSO named a format in all eight render-target slots.** The
   reference host's D3D12 refuses that (`0x80070057`), so every comparison that draws
   failed on the reference side. The client now leaves the slots past the count unknown.
4. **The reference process hung in about half of its runs.** `win32-linux` logged from
   inside `dl_iterate_phdr`; the first log line on a thread registers a thread-local
   destructor, which needs the loader lock that a `dlopen` on another thread holds while
   it waits for the walk. The log line is now written after the walk. The play branch has
   the same code; there the walk only logs when a library named `dxcompiler` or `dxil` is
   loaded.

With the `direct-vulkan` feature off the existing suites pass on this branch (renderer 587
and one known flaky test, shader 303, win32-linux 13).

## Merge with the play branch, 2026-11-30

Branch `merge-play-2026-11-30` in both worktrees. The renderer merge `5e76097` brings linux-native-opt 1db8c35 into direct-vulkan c23dcd7 (205 commits). The nativ64 merge `b7910e6` brings local-linux cbe014a into dc5b3c3 (108 commits). The adaptation commits follow each merge. No hardware run has been made with this tree.

**The D3D12 host keeps the play branch's shader cache key.** The translator fingerprint (`VICTORY_TRANSLATOR`, crates/victory-gpu/build.rs) hashes victory-shader's sources and manifest and the workspace lock file. The direct branch had changed all three, so the merged feature-off build printed `b27e062b...` where 1db8c35 prints `066dce44...`, and every cached translation and Prepare would have been redone. victory-shader is the play branch's again, byte for byte. Its test-only reference draw and dispatch client is copied into victory-vulkan's tests (`tests/fixtures/reference.rs`). The planner pairs root-constant index proofs with descriptors itself instead of calling `track_with_indices`. build.rs hashes the lock file without the packages only the direct host brings in. The merged tree prints `066dce44843036afa792abf034103134bbfb458908a04a20f91eb6e3050a6461` with the feature off and with it on, the same as a build of 1db8c35. `shader_cache.rs`, `pipeline/known.rs` (the pipeline fingerprint) and the Prepare code are the play branch's files unchanged.

**Interfaces the direct host follows.** The play branch's `Shader` has a masked pixel twin and two test constructors, which now carry `direct_stage`. VGPR numbers in the IR are 16 bits wide (folded wave64 programs reach 512), and the raw-address proof reads them at that width. `Container` keeps the bytes it was parsed from, so fixtures build containers as bytes. A null constant buffer view is now recorded as `View::Constant(0, 0)`. The direct host binds a zero-filled 64 KiB buffer for it; before this it failed the submission with `execute/empty buffer`. A bottom-of-pipe write into a fence's value now sets the reference host's waiting events; the direct host first refused it as `list/fence-value-write` and now writes it in order, as the next section says. In nativ64, the glue's new kernel read hook joins the other reference-only memory hooks. The BCPack decoder and its request list serve both hosts, since they fill title memory before a renderer sees it. The title patch layer and the import hook run for either host. The direct host refuses the two that feed the reference host (`ray-tracing-builder-import`, `port-descriptors-patch`). `nativ64-run --prepare` with the direct host now answers in the launcher's protocol: `prepare: refused ...` and exit 64. The launcher's new NVIDIA cache variables (`__GL_SHADER_DISK_CACHE_*`) are fixed values in every composed run, so a direct run gets them too. The direct host's own caches stay under `victory-cache/vulkan`.

One merged change was outside the feature: the direct branch had stopped thin lists from asking for the reference host. The reference path asks again as linux-native-opt does, and only the direct host skips the call.

[Refusal counters](direct-vulkan-refusals.md) lists what the direct host refuses or lacks after the merge.

Card-free results of the merged tree, 2026-11-30. Lavapipe (llvmpipe, Mesa 26.3.1) was the only Vulkan driver, and the processes ran without GPU device nodes and with `VICTORY_STATS=0`. `nativ64/scripts/test-direct-vulkan.sh` now takes `VICTORY_VK_TARGET` and `NATIV64_VK_TARGET` for its target directories; the run used separate ones.

| Suite | Before the merge, llvmpipe | Merged tree |
|---|---|---|
| Vulkan host with comparisons | 20 / 0 / 3 | 20 / 0 / 3 |
| Console PSO stream | 40 / 0 / 0 | 40 / 0 / 0 |
| Loader process and comparison cases | 47 / 0 / 25 | 49 / 0 / 25 |
| Allocation and window lifetime | 4 / 0 / 0 | 4 / 0 / 0 |
| Launcher (Qt) | 66 / 0 / 0 | 68 / 0 / 0 |

The two new process cases are `--root-bindings --null-cbv` and the Prepare refusal. The two new launcher tests came from the play branch. The 25 skipped comparisons need the reference D3D12 device, which vkd3d-proton does not create on llvmpipe.

With the feature off the merged tree ran the play branch's suites with the same results as a build of 1db8c35 in the same sandbox. victory-gpu passed 846, failed 1 and ignored 50; the play tip passed 845, failed 2 and ignored 50. victory-shader passed 390, failed 47 and ignored 13 on both. win32-linux passed 15 on both. The failing names on the merged tree are a subset of the play tip's. They are tests that need a card, plus `watch::tests::a_write_through_another_view_is_reported_at_the_guarded_one`, which failed once on the play tip and passed five times alone on both trees. In nativ64, nativ64 and nativ64-loader passed 535 with 3 ignored (533 on the play tip; the two extra tests are the direct branch's). The nativ64-gpu `xmem`, `wsi` and `xcrdapi` tests passed 69 with 1 ignored (67 on the play tip, plus two `xmem::pinned` tests). nativ64-victory passed 129 with 8 ignored, with the feature off and on, as on the play tip. `kernel_write::tests::around_brackets_the_write_and_skips_empty_ones` failed once on each tree in a full run and passed on the reruns. It filters a process-wide list of hook calls by stack address. victory-gpu's library tests with `direct-vulkan` on gave the same 846 / 1 / 50.

## Stoppers for a first title run, 2026-11-30

These come from reading the code. Nothing here was run against the title. Each item would have poisoned the direct host's queue or kept frames from presenting in the title's first frames. The counters are in [Refusal counters](direct-vulkan-refusals.md).

- **Missing slots.** The direct device, queue and list tables now install every slot the reference host's do, except device slot 10, the PC-style graphics PSO creation. That includes list slots 142 (`OMSetSampleMaskX`) and 146 (enhanced barrier groups), the pipeline syncs, queries and timestamps, the hints, the page-mapping copies and the device's two unknown pipeline methods, which the title calls in every run.
- **Fence values written by lists** land in order and wake their waiters, including a list's wait for that memory value.
- **Flags the reference host ignores** are now ignored and counted here too. Before, they poisoned the queue or refused the frame. They are the copy, ResetX and ExecuteX flags, value-write flushes, the PresentX parameters, and each plane's rectangles, color space and options.
- **One unsupported program or binding no longer stops every frame.** A refused PSO, a pipeline the worker cannot make, and a draw or dispatch whose capture fails are left out and counted. The rest of the submission runs. A failure while binding at execution still poisons.
- **Programs with BVH node tests** run under `VICTORY_RAYS_MISS=1` when their nodes are in title memory by number. `VICTORY_LEAVE_OUT` is honoured, and `VICTORY_THIN=1` is ignored, which the device logs.

Open: the masked pixel program twin for the sample mask, multiple viewports and scissors (still a poison), binding failures at execution, mesh and tessellation, the hardware ray tracing sidecar, Prepare and the descriptor ports. The title's own pipelines are in [Pipelines the title creates](#pipelines-the-title-creates-2026-12-06).

## Telling a stopped queue from left-out work, 2026-12-06

From outside, two failures of the direct host look alike. In the first, a refusal stops the queue, and no frame presents after it. In the second, a draw or dispatch is left out and counted, the queue goes on, and frames keep presenting with something missing. "Presented 100 frames" proves neither a picture nor a healthy run. The host now reports which of the two happened, where, and how much work it left out. The code is `crates/victory-gpu/src/vulkan/diag.rs`.

### First fatal reason and first counted refusal

The first reason that stops the queue is the fatal reason. The first refusal that leaves the queue going, whether it left work out or refused a call, is the first counted refusal. The host logs each once, with where it happened:

```
VIctory direct Vulkan: queue stopped, first fatal reason execute/copy exceeds resource at frame=3 token=0 queue=2 command=copy pipeline=-
VIctory direct Vulkan: first counted refusal execute/unreadable title memory at frame=1 token=0 queue=1 command=draw pipeline=vertex:8e51b8de58fa7587+pixel:a0c4ca95c910e031 (work left out or a call refused; the queue goes on)
```

| Field | Meaning |
|---|---|
| `frame` | Presents completed before the refusal, so the index of the frame being built. |
| `token` | The console frame token of the ExecuteX submission. 0 when there is none. |
| `queue` | The logical console queue, numbered from 1 in creation order. `-` outside a queue call, such as list recording or pipeline creation. |
| `command` | `draw`, `dispatch`, `indirect-draw`, `indirect-dispatch`, `mesh-dispatch`, `copy`, `clear`, `resolve`, `discard`, `barrier`, `value-write`, `memory-wait`, `list-state`, `execute`, `present`, `signal`, `wait`, `pipeline` or `device`. `-` when unknown. |
| `pipeline` | The bound pipeline's shaders as `<stage>:<hash>`, joined by `+`. The hashes are the 16 hex digits the reference host logs and `VICTORY_LEAVE_OUT` takes. `-` when there is none. |

The first-occurrence line of every counter now ends with the same site, for example `VIctory direct Vulkan: unsupported execute/unreadable title memory at frame=1 token=0 queue=1 command=draw pipeline=...`. The part before `at` is unchanged. Each reason keeps its first example and a count. At most 256 distinct reasons are kept; occurrences of later new reasons are counted together as `reasons_other`. A poison raised after its error has left the command, by ExecuteCommandLists on the title's thread or by the worker's loop, takes the site of the command that failed with that error.

### Draws, dispatches and presents

- A draw or dispatch is attempted when a list that holds it is executed. That includes those left out while the list was recorded: no pipeline, a mesh dispatch, a dispatch counted in threads. A list executed twice counts twice.
- It is retained when it is encoded on the Vulkan queue. An indirect execution counts as one draw or dispatch, and is retained unless one of its executions was left out.
- Work executed after the queue stopped is attempted and never retained.
- A present counts once the host has composed its frame, and on Wayland shown it. A present that fails, including every present after the queue stopped, counts as refused.
- The last-frame figures are the counts between the last two presents. Work still waiting on another logical queue at a present falls into the next frame. A frame is lossy when it retained fewer draws or dispatches than it attempted.

The summary line goes to stderr at the first present, every `VICTORY_VK_DIAG_EVERY` presents and at process exit. `draws` and `dispatches` read retained/attempted. At exit the line starts with `diag at exit`.

```
VIctory direct Vulkan: diag presents=2 refused-presents=0 draws=1/2 dispatches=0/0 last-frame-draws=1/2 last-frame-dispatches=0/0 lossy-frames=1 queue=healthy fatal=- first-counted="execute/unreadable title memory" reasons=1
```

A process killed by a signal, or ended by TerminateProcess, prints no exit line. The file then holds the last state written.

### Device identity

When the device starts, the host logs the physical device it selected and its driver:

```
VIctory direct Vulkan: device name="NVIDIA GeForce RTX 5090" vendor=0x10de device=0x2b85 driver="NVIDIA" driver-info="620.85.02" driver-version=620.85.2.0 (0x9b154080) api=1.4.357
```

`driver-version` decodes the raw value in the vendor's packing, 10.8.8.6 bits for NVIDIA and Vulkan's own for the others. `driver-info` is the driver's own version text. The same line is the `device` value of the summary file.

### Variables

| Variable | Effect |
|---|---|
| `VICTORY_VK_DIAG_EVERY=<n>` | Print the summary line every n presents. Default 300. With 0 the line appears only at the first present and at exit. |
| `VICTORY_VK_DIAG_FILE=<path>` | Also write the summary to this file. It is written when the device starts, at each new reason, when the queue stops, with each summary line and at exit. Each write replaces the whole file through a temporary file beside it. When it is unset or empty, the host writes no file. |

The host reads both once, at first use.

### Summary file

One `key=value` a line. The value runs to the end of the line and may contain spaces and `=`. Split each line at its first `=`.

| Key | Value |
|---|---|
| `format` | `victory-vk-diag 1` |
| `device` | The device identity line above, or `-` |
| `queue` | `healthy` or `stopped` |
| `presents`, `refused_presents` | Completed and refused presents |
| `draws_attempted`, `draws_retained`, `dispatches_attempted`, `dispatches_retained` | Totals |
| `last_frame_draws_attempted`, `last_frame_draws_retained`, `last_frame_dispatches_attempted`, `last_frame_dispatches_retained` | The frame the last present ended |
| `lossy_frames` | Presents whose frame retained less than it attempted |
| `fatal` | `-` when the queue has not stopped. Otherwise the `fatal.*` keys below |
| `first_counted` | `-` when nothing was refused. Otherwise the `first_counted.*` keys |
| `reasons`, `reasons_other` | Reasons kept, and occurrences of reasons past the bound |
| `reason.<i>.*` | One example per reason, sorted by reason, i from 0 |

Each example has `.reason`, `.count`, `.fatal`, which is 1 or 0, `.frame`, `.token`, `.queue`, `.command` and `.pipeline`, with the meanings of the log fields. The file of the second test case on the RX 9070 XT starts:

```
format=victory-vk-diag 1
device=name="AMD Radeon RX 9070 XT (RADV GFX1201)" vendor=0x1002 device=0x7550 driver="radv" driver-info="Mesa 26.3.1-arch3.5" driver-version=26.3.1 (0x06803001) api=1.4.363
queue=stopped
presents=3
refused_presents=1
draws_attempted=4
draws_retained=1
dispatches_attempted=0
dispatches_retained=0
last_frame_draws_attempted=0
last_frame_draws_retained=0
last_frame_dispatches_attempted=0
last_frame_dispatches_retained=0
lossy_frames=1
fatal.reason=execute/copy exceeds resource
fatal.count=1
fatal.fatal=1
fatal.frame=3
fatal.token=0
fatal.queue=2
fatal.command=copy
fatal.pipeline=-
first_counted.reason=execute/unreadable title memory
...
```

### Tests

`direct_diag` in victory-gpu runs two generated-client cases from victory-vulkan-client `workload::diag` in a process of its own. It installs an offscreen present output and sets `VICTORY_VK_DIAG_FILE` and `VICTORY_VK_DIAG_EVERY=1`.

- `omitted_then_drawn`: a frame clears to blue and presents. The next list draws from a vertex buffer in the first page, which the capture cannot read, so that draw is left out (`execute/unreadable title memory`). The same draw from a valid buffer then paints red, and the present must show red. The counters must show two draws attempted and one retained in that frame, the frame lossy, no fatal reason, and the left-out draw as the first counted refusal with its queue, frame and pipeline.
- `fatal_then_no_frame`: a frame clears to green and presents. A list copies 4096 bytes out of a 256-byte buffer, which stops the queue at ExecuteCommandLists (`execute/copy exceeds resource`). A later red frame must fail to present, and the last presented frame must stay green. The fatal reason must be recorded with command `copy` and its queue, the refused present counted, and the first counted refusal left as the first case's.

Both cases also read the file back. Six unit tests in `vulkan::diag` cover the book of reasons, its bound, the frame figures, nested sites, the choice of a fatal reason's site and the file's keys. Run the cases with the environment of `nativ64/scripts/test-direct-vulkan.sh`:

```sh
(cd victory-native && nice -n 19 cargo --config linux-native.toml test --locked --offline -j 8 \
  -p victory-gpu --features direct-vulkan --test direct_diag --target-dir target-vk)
```

Results on 2026-12-06, renderer tree of these commits:

| Device | `direct_diag` | `direct_stream` |
|---|---|---|
| llvmpipe, Mesa 26.3.1, API 1.4.363 | 2 / 0 / 0 | 42 / 0 / 0 |
| GeForce RTX 5090, NVIDIA 620.85.02, API 1.4.357 | 2 / 0 / 0 | 42 / 0 / 0 |
| Radeon RX 9070 XT, RADV GFX1201, Mesa 26.3.1, API 1.4.363 | 2 / 0 / 0 | 39 / 0 / 3 |

The three RADV skips are the stencil cases, for want of `D24_UNORM_S8_UINT`, as on the integrated Radeon before. On llvmpipe the victory-gpu library tests with `diagnostics,direct-vulkan` gave 863 passed, 1 failed and 50 ignored. That is the 857 of before plus the six new tests. The failure is the known card test `host::card_steps::tests::a_flights_texture_read_back_is_not_served_from_a_host_copy`. The standalone Vulkan-only core gave 20 / 0 / 1. nativ64-run of the vk-diag nativ64 tree builds against this tree. `nativ64/scripts/test-direct-vulkan.sh` does not run `direct_diag` yet.

In a first title run, the `device` line names the card. Then either `queue stopped, first fatal reason ...` gives the first blocker with its command and pipeline, or the queue stays healthy and `first counted refusal ...`, the per-reason lines and the `draws=retained/attempted` figures say what each frame left out.

## Pipelines the title creates, 2026-12-06

Title run 5 on the RTX 5090 ended at the first compute pipeline the title created, `eaaf3a4f6c87b080`. The planner refused it as `pipeline/raw-address-control-flow`, creation failed, and the title threw a C++ exception. The host had counted the refusal as one the queue survives. The title does not survive it. The reference host hands out a pipeline for every stream it can walk and drops the draws of one it cannot translate, and this host now does the same.

### What changed

- **Every pipeline creation succeeds.** A pipeline this host cannot plan is handed out without a plan. The host counts the refusal under its reason, one of `pipeline/<reason>`, `prepare/<reason>` or a stream reason. Draws and dispatches with that pipeline are left out and counted as `list/draw-without-pipeline` and `list/dispatch-without-pipeline`. The planner is `plan_for` in `crates/victory-gpu/src/pipeline/vulkan.rs`. Creation and the offline census below both call it.
- **Stream options the reference host ignores.** This host now takes them too. They are the node mask, the pipeline flags, a cached blob, view instancing, stream output and the console extensions of `CreateComputePipelineStateX`. A subobject of unknown size leaves the pipeline out as `pipeline-subobject-<n>`, a truncated stream as `pipeline-stream-truncated`, and a repeated subobject as `pipeline-stream-layout`.
- **Left out on purpose.** The reference host leaves these out as well, except the last group.
  - `pipeline/structure-builder-off` covers the programs of the console's ray-tracing structure builder in `XboxBvhBuilder.dll`, whose root parameters are spilled to memory. The reference host creates them and drops their dispatches unless `VICTORY_BVH_BUILDER=1`. `eaaf3a4f6c87b080` is one of them. It writes the empty header and node bounds of a structure through a root view.
  - `pipeline/left-out: <why>` covers what `left_out` in the reference host's `make.rs` leaves out. With the builder off that is the ray-tracing hit resolve, `CS_RaytracingResolve`. With `VICTORY_RAYS_MISS=1` it is also the skinning for rays.
  - `pipeline/unsupported-stage-<stage>` covers hull, domain, geometry, amplification and mesh programs. The reference host runs these. This host does not yet.
- **Raw addresses under control flow.** The address proof in `pipeline/vulkan/address.rs` now accepts programs that branch and loop. The `v_mov_b32` that defines an address register is found by its SSA value anywhere in the program. It must have run with the access's EXEC or with the program's entry EXEC, so that no active lane keeps an older value. An address joined from two paths is still refused. An access outside the first block is conditional. When its root constants name no page this host can bind, such as a null pointer the branch tests, it binds none. If a lane reaches it anyway, the fault buffer catches it and the queue stops with `unresolved-shader-address`.
- **Conservative rasterization** uses `VK_EXT_conservative_rasterization` in overestimate mode where the device has it. Otherwise the pipeline worker refuses `conservative-raster`. `ForcedSampleCount` and antialiased lines are still refused as `raster-extensions`.
- **Other creation options.** This host now takes what the reference host takes: a queue's priority, flags and node mask, the flags of a multisample quality query, a committed resource's protected session and castable formats, and frame waits for other events, with lists or flags, or before the origin event was scheduled. A resource this host cannot describe is handed out unregistered and counted as `resource/<reason>`. Its uses fail their capture and are left out.
- **More precise reasons.** `dynamic-descriptor-index` now names where the descriptor comes from. `/resource-heap` and `/sampler-heap` are SM 6.6 heap indexing. `/root-view` and `/root-constants` are the other two cases.

### Census of the title's pipelines

A reference-host run with `VICTORY_PIPELINE_BOOK=1` keeps every pipeline the title created. The containers go to `known-shaders.bin`, the stages and graphics state to `known-pipelines.bin`. `early-pipelines.txt` lists the pipelines earlier runs drew with. The census puts each pipeline through `plan_for` without a device. It runs from `crates/victory-gpu/tests/title_pipelines.rs`:

```sh
(cd victory-native && VICTORY_TITLE_PIPELINES=$HOME/.local/state/nativ64-launcher/victory-cache/pipelines \
  VICTORY_CENSUS=1 VICTORY_RAYS_MISS=1 VICTORY_CENSUS_OUT=/tmp/census.txt \
  nice -n 19 cargo --config linux-native.toml test --release --locked --offline -j 8 \
  -p victory-gpu --features direct-vulkan --test title_pipelines --target-dir target-vk)
```

Without `VICTORY_CENSUS=1` the same test is the fixture for `eaaf3a4f6c87b080`. It plans the title's container, then creates the pipeline through the PSO stream on a device and dispatches with it. Without `VICTORY_TITLE_PIPELINES` it skips. The title's bytes stay out of git.

The census cannot see everything a run sees:

- The root signature is not in the book, and only the builder's containers carry one, so almost every pipeline is planned without one. Checks against it are skipped.
- Stream subobjects are not in the book either. Formats are the reference host's PC formats.
- The work of the pipeline worker is not included: the dxil-spirv conversion and the driver's pipeline. A failure there leaves the draws out at execution (`execute/*-pipeline-unavailable`).
- Only the first reason of each pipeline is counted.

Result on 2026-12-06, wave 32 (the RTX 5090's), `VICTORY_RAYS_MISS=1`. The book holds 94,331 pipelines, and 4,185 of them are listed as drawn with.

| Verdict | All | Drawn with |
|---|---:|---:|
| Planned | 7,799 | 883 |
| `unsupported-stage-mesh` | 35,239 | 2,120 |
| `dynamic-descriptor-index/resource-heap` | 2,658 | 667 |
| `left-out: shades ray-tracing hits without BVH` (as on the reference host) | 1,000 | 436 |
| `dynamic-descriptor-index/sampler-heap` | 47,412 | 35 |
| `missing pipeline shader` (no pixel program: depth only) | 61 | 18 |
| `unproved-raw-address` (pointers loaded from memory) | 59 | 14 |
| `left-out: skins meshes only for rays` (as on the reference host) | 30 | 12 |
| `structure-builder-off` (as on the reference host) | 52 | 0 |
| translator refusals (no wave32 lowering, a descriptor read as data) | 21 | 0 |

Before this change, all 59 `unproved-raw-address` pipelines were refused as `raw-address-control-flow`. The relaxed proof rescues none of them, which I did not expect. They are the ray-tracing walkers and gathers, `CS_RTShadowTrace*`, `CS_RaytraceVBuffer*`, `CS_ScreenProbes_TraceRays*` and `CS_*GatherVBuffer*`. Their addresses come from buffer descriptors and from memory, not from root constants. The 15 pipelines refused as `raster-extensions` before conservative rasterization are all planned now.

What a first frame still needs on this host, by drawn pipelines lost:

1. **Mesh pipelines**, 2,120 of the 4,185. This is most of the scene's geometry.
2. **Resource heap indexing**, 667, through `ResourceDescriptorHeap[i]`. Hair simulation, particles, lights, tree culling, terrain and shadow passes use it.
3. **Sampler heap indexing**, 35 drawn but 47,412 in all.
4. **Depth-only pipelines**, 18. These are graphics pipelines without a pixel program.
5. **Pointers loaded from memory**, 14 ray-tracing passes. With rays all missing, the reference host still runs them.

## Hardware acceptance and follow-up

1. Run the two-process comparisons, opaque pipeline-cache checks and both Wayland cases on the 5090 and RADV. Require the integer, typed and color oracles to pass. Check the skip summary, the normalized acquired-image readback and the window’s resize count.
2. Add persistent multisample placement when sample-aware console address equations and independent offset vectors are available. Write distinct input samples, draw into one sample mask, resolve and check both the resolve and the original placed bytes. Change one sample and repeat on Series X and S layouts.
3. Extend raw addressing to GPU-derived page selections. Use a generated pointer chain with a page crossing, an unmapped-page control and a producer/consumer remap. Check the fenced destination and that the replacement page keeps its sentinel.
