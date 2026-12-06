# Licences

The repository as a whole, and every binary built from it, is distributed under the GNU
General Public License, version 3 or later ([LICENSE](LICENSE)). larp and VIctory are
GPL-3.0-or-later, `nativ64-run` links them, and code from them was copied into the nativ64
crates. Files that came with another licence keep their notices, and that licence still
covers them where they are used on their own.

| Folder | Licence of the files there | Licence files |
| --- | --- | --- |
| `larp-native/` (larp's crates) | GPL-3.0-or-later | `larp-native/LICENSE` |
| `larp-native/crates/larp-gpu/d3d12ma/` (D3D12 Memory Allocator) | MIT | `larp-native/crates/larp-gpu/d3d12ma/NOTICES.txt` |
| `nativ64/crates/nativ64-larp/`, `nativ64/crates/nativ64-victory/src/` | GPL-3.0-or-later | `LICENSE` |
| `nativ64/` (the other crates and the launcher) | MIT OR Apache-2.0, with files that hold code copied from larp under GPL-3.0-or-later | `nativ64/LICENSE-MIT`, `nativ64/LICENSE-APACHE`, `nativ64/THIRD_PARTY.md` |
| `native-d3d12/dxgi-wayland/` | MIT OR Apache-2.0 | `nativ64/LICENSE-MIT`, `nativ64/LICENSE-APACHE` |
| `native-d3d12/patches/windows-rs/` (changes to the `windows` crates) | MIT OR Apache-2.0, as those crates | the crates' own licence files |
| `patches/vkd3d-proton/` (changes to vkd3d-proton) | LGPL-2.1-or-later, as vkd3d-proton | vkd3d-proton's `COPYING` |
| `vulkan-engine/victory-native/` (VIctory's renderer with the direct Vulkan host) | GPL-3.0-or-later | `LICENSE` |
| `vulkan-engine/nativ64/` | as `nativ64/` above; `crates/nativ64-victory/` is GPL-3.0-or-later | as above |
| `build.sh`, `package.sh`, `run.sh`, `scripts/`, `packaging/` | GPL-3.0-or-later | `LICENSE` |

What `build.sh` downloads and the release tarball carries, each under its own licence (the
texts are in the tarball's `licenses/` folder):

- larp's replacement shaders (HLSL, compiled to DXIL in the tarball), GPL-3.0-or-later:
  <https://github.com/gamingwithhomie/larp>
- vkd3d-proton, LGPL-2.1-or-later: <https://github.com/HansKristian-Work/vkd3d-proton>
- dxil-spirv, MIT: <https://github.com/HansKristian-Work/dxil-spirv>
- the DirectX Shader Compiler's `libdxcompiler.so` and `libdxil.so`, release v1.9.2609, under
  the licences of that release (LLVM's and Microsoft's):
  <https://github.com/microsoft/DirectXShaderCompiler>
- the Rust crates of `Cargo.lock`, each under its own licence (MIT or Apache-2.0 for most)
- the GCC C++ runtime (`libstdc++`, `libgcc_s`), GPL-3.0 with the GCC Runtime Library
  Exception

No game files, console system files or anything extracted from them are part of this
repository or of the release.
