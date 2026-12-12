# Licences

Larp and the parts of nativ64 copied from it use GPL-3.0-or-later. The NGX library linked
by the build is proprietary. Do not assume the GPL grants rights to redistribute NGX.
Section 4(e) of the NVIDIA RTX SDKs licence restricts use with open source licences.
Review the terms before distributing a linked binary.

| Folder | Licence of the files there | Licence files |
| --- | --- | --- |
| `larp-native/` (larp's crates) | GPL-3.0-or-later | `larp-native/LICENSE` |
| `larp-native/crates/larp-gpu/d3d12ma/D3D12MemAlloc.{cpp,h}` (AMD D3D12 Memory Allocator) | MIT | `larp-native/crates/larp-gpu/d3d12ma/NOTICES.txt` |
| `larp-native/crates/larp-formats/src/texture.rs` | AMD addrlib via Mesa, MIT | file header |
| `larp-native/crates/larp-shader/src/gfx10/opcodes.rs` | Mesa ACO tables (Valve), MIT | file header |
| `larp-native/crates/larp-formats/src/xma.rs`, `src/xma/tables.rs` in that crate | FFmpeg WMA Pro, LGPL-2.1-or-later, used here under GPL-3.0-or-later | file headers |
| `nativ64/crates/nativ64-larp/` | GPL-3.0-or-later | `LICENSE` |
| `nativ64/` (the other crates and the launcher) | MIT OR Apache-2.0, with files that hold code copied from larp under GPL-3.0-or-later | `nativ64/LICENSE-MIT`, `nativ64/LICENSE-APACHE`, `nativ64/THIRD_PARTY.md` |
| `nativ64/crates/nativ64-vkx/` | MIT OR Apache-2.0 | `nativ64/LICENSE-MIT`, `nativ64/LICENSE-APACHE` |
| `vkx-native/` (the donated vkx renderer) | Donated by the shared port's author; no separate licence file. Built into `libvkx.a` and linked into the GPL-3.0-or-later runner. | provenance in the tree's notes |
| `native-d3d12/dxgi-wayland/` | MIT OR Apache-2.0 | `nativ64/LICENSE-MIT`, `nativ64/LICENSE-APACHE` |
| `native-d3d12/patches/windows-rs/` (changes to the `windows` crates) | MIT OR Apache-2.0, as those crates | the crates' own licence files |
| `patches/vkd3d-proton/` (changes to vkd3d-proton) | LGPL-2.1-or-later, as vkd3d-proton | vkd3d-proton's `COPYING` |
| `larp-native/crates/larp-gpu/src/nis/` | NVIDIA Image Scaling, MIT | `src/nis/LICENSE.txt` in that crate |
| `larp-native/crates/larp-gpu/fsr-vk/sdk.patch` | FSR 3.1.6 and Vulkan backend context from AMD, MIT | `fsr-vk/LICENSE-AMD` in that crate |
| NVIDIA DLSS SDK v310.9.16 (build input) | NVIDIA RTX SDKs licence, not GPL. The build uses NGX headers and links `libnvsdk_ngx.a`. | SDK `LICENSE.txt` |
| FidelityFX SDK v2.4.0 (build input) | MIT for the FSR 3 and Vulkan backend sources. Other SDK files have separate terms. | SDK `Kits/FidelityFX/docs/license.md` and `3rdpartynotice.md` |
| `build.sh`, `package.sh`, `run.sh`, `scripts/`, `packaging/` | GPL-3.0-or-later | `LICENSE` |

What `build.sh` downloads and the release tarball carries, each under its own licence (the
texts are in the tarball's `licenses/` folder):

- larp's replacement shaders (HLSL, compiled to DXIL in the tarball), GPL-3.0-or-later:
  <https://github.com/gamingwithhomie/larp>
- vkd3d-proton, LGPL-2.1-or-later: <https://github.com/HansKristian-Work/vkd3d-proton>
- dxil-spirv, MIT: <https://github.com/HansKristian-Work/dxil-spirv>
- the DLSS feature libraries (SR/FG/RR) in `lib/dlss/`, from the NVIDIA DLSS SDK v310.9.16,
  under the NVIDIA RTX SDKs licence (`licenses/NVIDIA-RTX-SDK.txt`): redistributed as object
  code incorporated in this application, not as a stand-alone product. DLSS 5's
  `nvngx_dlssnr.dll` is not bundled — it is a user drop-in (see the README)
- the DirectX Shader Compiler's `libdxcompiler.so` and `libdxil.so`, release v1.9.2609, under
  the licences of that release (LLVM's and Microsoft's):
  <https://github.com/microsoft/DirectXShaderCompiler>
- the Rust crates of `Cargo.lock`, each under its own licence (MIT or Apache-2.0 for most)
- the GCC C++ runtime (`libstdc++`, `libgcc_s`), GPL-3.0 with the GCC Runtime Library
  Exception

## Bundled FSR 4 (experimental) provider and assets

The sidecar adapts fsr4-vk code under GPL-3.0-only. The full text is in
`fsr4-sidecar/LICENSE` in the tree and `licenses/fsr4-sidecar-GPL-3.0.txt` in the release.
The model weights and converted shaders come from `amd_fidelityfx_upscaler_dx12.dll`
version 4.1.1.2740, SHA-256 `d0dcccc74a43c44ba435b7a369b456e0970d8a4464e4bd683119b374f2c9fb46`.
FidelityFX SDK 2.3.0 at `60f4ea81909200d8542eca14dccb2628b763a9a3` lists
that DLL among its MIT exceptions. See the [AMD notice](licenses/AMD-FidelityFX-SDK-MIT.md)
and [complete SDK terms](licenses/AMD-FidelityFX-SDK-license.md).

The release carries prepared runtime payloads, not the DLL. The public tree builds the
provider but does not extract or convert the DLL. To repackage, use this release's
`lib/fsr4/assets` as the build input. `lib/fsr4/assets.sha256` lists each stored file;
the sidecar's compiled catalog maps shader requests to those files and checks hashes
when it loads them. AMD does not sponsor this project.

## Bundled vkx renderer, custom shaders and the DLSS 5 drop-in

The vkx renderer (`vkx-native/`) is donated code, built into `libvkx.a` and linked into the
runner. The release bundles the libraries it needs beyond glibc and the driver in `lib/deps/`:
SDL3 (zlib), libzstd (BSD-3-Clause/GPL-2.0 dual), liburing (MIT/LGPL-2.1 dual) and the C++
runtime. The build also uses glslc (Apache-2.0) at build time.

The custom shader pack in `lib/vkx-shaders/` is the donated renderer's built shaders, staged
from a build input (`NATIV64_VKX_SHADERS`); the public source does not hold it.

NVIDIA's DLSS 5 neural rendering library (`nvngx_dlssnr.dll`) is **not** bundled: it is
NVIDIA's proprietary binary with no redistribution licence. It is a user drop-in (see the
README); `package.sh` refuses to package it. The NGX static library linked at build time is
under the NVIDIA RTX SDKs licence above.

No game files, console system files or anything extracted from them are part of this
repository or of the release.

## The AppImage's system components

The AppImage holds the tarball's files plus components from Arch Linux packages that a tarball
leaves to the system: glibc (LGPL-2.1-or-later), Python (PSF-2.0), Qt 6 and PySide6
(LGPL-3.0-only), the Khronos Vulkan loader (Apache-2.0), SDL3 (Zlib), ICU, HarfBuzz, FreeType,
fontconfig, GLib, libxcb, Wayland, xkbcommon, OpenSSL and the other libraries they load. The
image keeps each package's licence files in its `licenses/` folder; `--appimage-extract` unpacks
them. Their source code is Arch Linux's, at the versions BUILD-INFO inside the image lists.
