#!/usr/bin/env bash
# Builds the port from a fresh clone. Everything goes into build/; the result is build/stage,
# laid out as the release tarball, and ./run.sh runs it from there.
#
# Usage:
#   ./build.sh [options]       build and stage
#   ./build.sh check           only check the tools and say what is missing
#
# Options:
#   --no-diagnostics           skip the second nativ64-run with larp's diagnostics
#   --vkd3d LIST               vkd3d-proton builds to make, comma-separated, or "all"
#                              (default: player,diag2; others: diag2s, bigheap, v32-diag2, v32-bigheap)
#
# Environment:
#   JOBS=N                     parallel jobs for cargo, ninja and cmake (default: nproc)
#   CARGO_TARGET_DIR=DIR       cargo's output (default: build/cargo)
#   VKD3D_SRC=DIR              a local vkd3d-proton clone to copy instead of cloning from GitHub
#                              (it must hold the pinned commits and its submodules)
#   LARP_SRC=DIR               a local clone of upstream larp holding the pinned commit, to read
#                              the replacement shaders from instead of fetching them
#   DXC=FILE                   a dxc program to use instead of downloading the pinned release
#                              (its ../lib must hold libdxcompiler.so and libdxil.so)
#   LARP_DLSS_SDK, LARP_FSR_SDK   existing SDK checkouts holding the pinned commits
#   LARP_FSR4_ASSETS=DIR       prepared model assets (e.g. from the release tarball)
#   CARGO_NET_OFFLINE=true     cargo uses only its cache
#
# It downloads crates from crates.io, vkd3d-proton (with its submodules, among them
# dxil-spirv), larp's replacement shaders, DXC and the DLSS and FidelityFX SDKs.
# It never downloads or reads game files. Running it again redoes only what changed.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
BUILD="$ROOT/build"
STAGE="$BUILD/stage"
JOBS=${JOBS:-$(nproc 2>/dev/null || echo 4)}
TARGET=${CARGO_TARGET_DIR:-$BUILD/cargo}
unset CARGO_TARGET_DIR  # each build below names its own folder under $TARGET

RUST_TOOLCHAIN=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml")
RUST_MIN=1.88

VKD3D_URL=https://github.com/HansKristian-Work/vkd3d-proton.git
# vkd3d-proton 2.x line the port was played on, and 3.2.
VKD3D_REV_MAIN=71cae091b06571e51446cf2a937f0b04c237c04d
VKD3D_REV_V32=16ff748bd71a8662ac993fdf66f79370357608c4

# larp's replacement shaders (HLSL), from upstream larp: the commit, and the git tree id of its
# shaders/ folder, which is checked after the fetch (a content checksum of every file).
LARP_URL=https://github.com/gamingwithhomie/larp.git
LARP_COMMIT=235cae5c08e8c1fbb54bd790a488450a47d42b9a
LARP_SHADERS_TREE=0872619b2c58858386e258f65fe29a25ae831952

# Public SDK tags and their immutable commit IDs.
DLSS_REV=9981c6350dc58c0ce21f024fd65e31e851c31689
FSR_REV=7539ae8b6568ad29ed78a753404351daf3b5cca7

DXC_VERSION=v1.9.2609
DXC_URL=https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.9.2609/linux_dxc_2026_09_28.x86_x64.tar.gz
DXC_SHA256=96faadc7f5c282d2ffda49804beb4c3ee38127bc252b723234e3c5cdf7aa39a1

# The windows crates nativ64's Cargo.toml patches in from native-d3d12/winrs, at the versions
# the patches name, with their crates.io checksums.
WINRS_CRATES=(
    "windows 0.62.2 527fadee13e0c05939a6a05d5bd6eec6cd2e3dbd648b9f8e447c6518133d8580"
    "windows-core 0.62.2 b8e83a14d34d0623b51dce9581199302a221863196a1dde71a7663a4c2be9deb"
    "windows-future 0.3.2 e1d6f90251fe18a279739e78025bd6ddc52a7e22f921070ccdc67dde84c605cb"
    "windows-result 0.4.1 7781fa89eaf60850ac3d2da7af8e5242a5ea78d1a11c49bf2910bb5a73853eb5"
    "windows-strings 0.5.1 7837d08f69c77cf6b07689544538e017c1bfcf57e34b4c0ff58e6c2cd3b37091"
)

say() { printf '==> %s\n' "$*"; }
die() { printf 'build.sh: %s\n' "$*" >&2; exit 1; }

WITH_DIAG=1
VKD3D_BUILDS=player,diag2

# 1. Tools

# need <what> <arch> <fedora> <debian>: one missing tool with its package names.
MISSING=()
need() { MISSING+=("$(printf '%-34s Arch: %-22s Fedora: %-22s Debian/Ubuntu: %s' "$1" "$2" "$3" "$4")"); }

check_tools() {
    local warn=()
    MISSING=()
    command -v git >/dev/null || need git git git git
    command -v curl >/dev/null || need curl curl curl curl
    command -v tar >/dev/null || need tar tar tar tar
    command -v patch >/dev/null || need patch patch patch patch
    command -v sha256sum >/dev/null || need "sha256sum" coreutils coreutils coreutils
    command -v cc >/dev/null || command -v gcc >/dev/null || need "C compiler (cc)" base-devel gcc build-essential
    command -v c++ >/dev/null || command -v g++ >/dev/null || need "C++ compiler (c++)" base-devel gcc-c++ build-essential
    command -v nm >/dev/null || need "nm" binutils binutils binutils
    command -v pkg-config >/dev/null || command -v pkgconf >/dev/null || need pkg-config pkgconf pkgconf-pkg-config pkg-config
    if command -v pkg-config >/dev/null; then
        pkg-config --exists vulkan || need "Vulkan headers and loader" vulkan-devel vulkan-loader-devel libvulkan-dev
        pkg-config --exists zlib || need "zlib headers" zlib zlib-devel zlib1g-dev
    fi
    command -v meson >/dev/null || need meson meson meson meson
    command -v ninja >/dev/null || need ninja ninja ninja-build ninja-build
    command -v cmake >/dev/null || need cmake cmake cmake cmake
    command -v glslang >/dev/null || command -v glslangValidator >/dev/null || need "glslang (glslangValidator)" glslang glslang glslang-tools
    command -v clang >/dev/null || need "clang (the vkx renderer)" clang clang clang
    command -v glslc >/dev/null || need "glslc (vkx's GLSL)" shaderc glslc glslc
    if command -v pkg-config >/dev/null; then
        pkg-config --exists sdl3 || need "SDL3 (vkx's window)" sdl3 sdl3-devel libsdl3-dev
        pkg-config --exists libzstd || need "libzstd (vkx)" libzstd libzstd-devel libzstd-dev
        pkg-config --exists liburing || need "liburing (vkx)" liburing liburing-devel liburing-dev
        pkg-config --exists libblake3 || need "libblake3 (vkx census)" libblake3 libblake3-devel libblake3-dev
        pkg-config --exists SPIRV-Tools || need "SPIRV-Tools (vkx census)" spirv-tools spirv-tools-devel spirv-tools
    fi
    command -v widl >/dev/null || command -v widl-stable >/dev/null \
        || need "widl (vkd3d-proton's IDL compiler)" wine wine-devel "wine64-tools (widl-stable)"
    if command -v python3 >/dev/null; then
        python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))' \
            || need "python3 3.11 or later" python python3 python3
        python3 -c 'import PySide6' 2>/dev/null \
            || warn+=("PySide6 (the launcher's window; its command line works without it): Arch: pyside6, Fedora: python3-pyside6, Debian/Ubuntu: python3-pyside6.qtwidgets")
    else
        need "python3 3.11 or later" python python3 python3
    fi
    if command -v rustup >/dev/null; then
        :
    elif command -v cargo >/dev/null && command -v rustc >/dev/null; then
        local v
        v=$(rustc --version | awk '{print $2}')
        if ! printf '%s\n%s\n' "$RUST_MIN" "$v" | sort -V -C; then
            need "Rust $RUST_MIN or later (rustc is $v)" rustup rustup rustup
        elif [[ $v != "$RUST_TOOLCHAIN" ]]; then
            warn+=("Rust $v, not the pinned $RUST_TOOLCHAIN (rust-toolchain.toml): it should work; with rustup the pinned one is used")
        fi
    else
        need "Rust (rustup, or cargo and rustc)" rustup rustup rustup
    fi
    command -v systemd-run >/dev/null || warn+=("systemd-run: runs bound the title's memory with it; without it they run unbounded")
    local w
    for w in "${warn[@]}"; do printf 'build.sh: note: %s\n' "$w" >&2; done
    if [[ ${#MISSING[@]} -gt 0 ]]; then
        printf 'build.sh: missing tools (with their package names):\n' >&2
        printf '  - %s\n' "${MISSING[@]}" >&2
        exit 1
    fi
}

# 2. Rust

rust() {
    if command -v rustup >/dev/null; then
        if ! rustup run "$RUST_TOOLCHAIN" rustc --version >/dev/null 2>&1; then
            say "rust: installing the pinned toolchain $RUST_TOOLCHAIN (rustup)"
            rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal
        fi
        export RUSTUP_TOOLCHAIN=$RUST_TOOLCHAIN
    fi
    say "rust: $(rustc --version)"
}

# 3. The windows crates

crate_file() {  # crate_file <name> <version> <sha256>: a checked .crate file's path
    local name=$1 version=$2 sum=$3 f
    local cargo_home=${CARGO_HOME:-$HOME/.cargo}
    for f in "$cargo_home"/registry/cache/*/"$name-$version.crate"; do
        if [[ -f $f ]] && echo "$sum  $f" | sha256sum -c --status; then
            echo "$f"
            return
        fi
    done
    mkdir -p "$BUILD/crates"
    f="$BUILD/crates/$name-$version.crate"
    if ! { [[ -f $f ]] && echo "$sum  $f" | sha256sum -c --status; }; then
        [[ ${CARGO_NET_OFFLINE:-} != true ]] || die "$name $version is not in cargo's cache and CARGO_NET_OFFLINE=true"
        say "windows crates: downloading $name $version from crates.io" >&2
        curl -fsSL -o "$f.part" "https://static.crates.io/crates/$name/$name-$version.crate"
        echo "$sum  $f.part" | sha256sum -c --status || die "$name $version: checksum mismatch"
        mv "$f.part" "$f"
    fi
    echo "$f"
}

winrs() {
    local dir="$ROOT/native-d3d12/winrs" patches="$ROOT/native-d3d12/patches/windows-rs"
    local line name version sum stamp work f p
    mkdir -p "$dir"
    for line in "${WINRS_CRATES[@]}"; do
        read -r name version sum <<<"$line"
        p="$patches/$name-$version.patch"
        [[ -f $p ]] || die "no patch $p"
        stamp="$version $(sha256sum <"$p" | cut -d' ' -f1)"
        if [[ -f $dir/$name/.patched && $(<"$dir/$name/.patched") == "$stamp" ]]; then
            continue
        fi
        say "windows crates: $name $version"
        f=$(crate_file "$name" "$version" "$sum")
        work=$(mktemp -d "$BUILD/winrs.XXXXXX")
        tar -xzf "$f" -C "$work"
        (cd "$work" && patch -s --batch -p1 --no-backup-if-mismatch <"$p") || { rm -rf "$work"; die "$p does not apply"; }
        printf '%s\n' "$stamp" >"$work/$name-$version/.patched"
        rm -rf "${dir:?}/${name:?}"
        mv "$work/$name-$version" "$dir/$name"
        rm -rf "$work"
    done
}

# 4. vkd3d-proton and dxil-spirv

vkd3d_rev() { case $1 in v32-*) echo "$VKD3D_REV_V32" ;; *) echo "$VKD3D_REV_MAIN" ;; esac; }
vkd3d_patches() {  # the patches of a build, in order
    case $1 in
        player|diag2|v32-diag2) echo diag2 ;;
        diag2s|v32-diag2s) echo diag2 scratch-counts ;;
        bigheap|v32-bigheap) echo diag2 bigheap ;;
        *) die "unknown vkd3d-proton build: $1 (player, diag2, diag2s, bigheap, v32-diag2, v32-bigheap)" ;;
    esac
}

vkd3d_pristine() {  # vkd3d_pristine <rev>: an unpatched checkout of <rev> with its submodules
    local rev=$1 src="$BUILD/vkd3d/src-${1:0:8}"
    if [[ ! -f $src/.complete ]]; then
        rm -rf "$src"
        mkdir -p "$BUILD/vkd3d"
        if [[ -n ${VKD3D_SRC:-} ]]; then
            say "vkd3d-proton: copying $VKD3D_SRC (${rev:0:8})" >&2
            git clone --quiet --no-checkout "$VKD3D_SRC" "$src"
        else
            say "vkd3d-proton: cloning $VKD3D_URL (${rev:0:8})" >&2
            git clone --quiet --no-checkout "$VKD3D_URL" "$src"
        fi
        git -C "$src" checkout --quiet "$rev"
        if [[ -n ${VKD3D_SRC:-} ]]; then
            # Submodules from the local clone's own checkouts when it has them.
            local path
            git -C "$src" submodule init --quiet
            while read -r path; do
                [[ -d $VKD3D_SRC/$path/.git || -f $VKD3D_SRC/$path/.git ]] \
                    && git -C "$src" config "submodule.$path.url" "$VKD3D_SRC/$path"
            done < <(git -C "$src" config --file .gitmodules --get-regexp '^submodule\..*\.path$' | awk '{print $2}')
        fi
        git -C "$src" -c protocol.file.allow=always submodule --quiet update --init --recursive
        touch "$src/.complete"
    fi
    [[ $(git -C "$src" rev-parse HEAD) == "$rev" ]] || die "$src is not at $rev"
    echo "$src"
}

vkd3d_build() {  # vkd3d_build <name>: build/stage/lib/vkd3d/prefix-<name>/lib
    local name=$1 rev pristine src bld inst out stamp p
    rev=$(vkd3d_rev "$name")
    local patches patch_list ndebug=false trace=true
    patch_list=$(vkd3d_patches "$name")
    read -ra patches <<<"$patch_list"
    if [[ $name == player ]]; then ndebug=true; trace=false; fi
    stamp="$rev"
    for p in "${patches[@]}"; do
        [[ -f $ROOT/patches/vkd3d-proton/$p.patch ]] || die "no patch patches/vkd3d-proton/$p.patch"
        stamp+=" $p:$(sha256sum <"$ROOT/patches/vkd3d-proton/$p.patch" | cut -c1-16)"
    done
    src="$BUILD/vkd3d/src-$name" bld="$BUILD/vkd3d/build-$name" inst="$BUILD/vkd3d/install-$name"
    out="$STAGE/lib/vkd3d/prefix-$name/lib"
    if [[ -f $BUILD/vkd3d/$name.stamp && $(<"$BUILD/vkd3d/$name.stamp") == "$stamp" \
          && -f $out/libvkd3d-proton-d3d12.so && -f $out/libvkd3d-proton-d3d12core.so ]]; then
        say "vkd3d-proton $name: up to date"
        return
    fi
    rm -f "$BUILD/vkd3d/$name.stamp"
    if [[ ! -f $src/.patched || $(<"$src/.patched") != "$stamp" ]]; then
        pristine=$(vkd3d_pristine "$rev")
        rm -rf "$src" "$bld"
        cp -a "$pristine" "$src"
        for p in "${patches[@]}"; do
            git -C "$src" apply "$ROOT/patches/vkd3d-proton/$p.patch" || die "patches/vkd3d-proton/$p.patch does not apply"
        done
        printf '%s\n' "$stamp" >"$src/.patched"
    fi
    if [[ ! -f $bld/build.ninja ]]; then
        rm -rf "$bld"
        say "vkd3d-proton $name: meson setup"
        # No path of this machine in the libraries (assert messages carry file names).
        meson setup "$bld" "$src" --buildtype=release -Db_ndebug="$ndebug" -Dlibdir=lib -Denable_trace="$trace" \
            -Dc_args="-ffile-prefix-map=$src=vkd3d-proton -ffile-prefix-map=$bld=vkd3d-build" \
            --prefix="$inst" >"$BUILD/vkd3d/meson-$name.log" 2>&1 \
            || { tail -n 30 "$BUILD/vkd3d/meson-$name.log" >&2; die "meson setup failed (log: build/vkd3d/meson-$name.log)"; }
    fi
    say "vkd3d-proton $name: ninja -j $JOBS"
    rm -rf "$inst"
    ninja -C "$bld" -j "$JOBS" install >"$BUILD/vkd3d/ninja-$name.log" 2>&1 \
        || { tail -n 30 "$BUILD/vkd3d/ninja-$name.log" >&2; die "the vkd3d-proton build failed (log: build/vkd3d/ninja-$name.log)"; }
    rm -rf "$out"
    mkdir -p "$out"
    cp -L "$inst/lib/libvkd3d-proton-d3d12.so" "$inst/lib/libvkd3d-proton-d3d12core.so" "$out/"
    mkdir -p "$BUILD/licenses"
    cp "$src/COPYING" "$BUILD/licenses/vkd3d-proton-LGPL-2.1.txt"
    printf '%s\n' "$stamp" >"$BUILD/vkd3d/$name.stamp"
}

dxil_spirv() {  # build/stage/lib/dxil-spirv/libdxil-spirv-c-shared.so, from vkd3d-proton's submodule
    local src bld="$BUILD/dxil-spirv/build" out="$STAGE/lib/dxil-spirv" rev
    src="$(vkd3d_pristine "$VKD3D_REV_MAIN")/subprojects/dxil-spirv"
    rev="$(git -C "$src" rev-parse HEAD) with-soname"
    if [[ -f $BUILD/dxil-spirv/stamp && $(<"$BUILD/dxil-spirv/stamp") == "$rev" && -f $out/libdxil-spirv-c-shared.so ]]; then
        say "dxil-spirv: up to date"
        return
    fi
    say "dxil-spirv ${rev:0:8}: cmake -j $JOBS"
    mkdir -p "$BUILD/dxil-spirv"
    local flags="-ffile-prefix-map=$src=dxil-spirv -ffile-prefix-map=$bld=dxil-spirv-build"
    cmake -S "$src" -B "$bld" -G Ninja -DCMAKE_BUILD_TYPE=Release -DDXIL_SPIRV_CLI=OFF \
        -DCMAKE_C_FLAGS="$flags" -DCMAKE_CXX_FLAGS="$flags" >"$BUILD/dxil-spirv/cmake.log" 2>&1 \
        || { tail -n 30 "$BUILD/dxil-spirv/cmake.log" >&2; die "cmake failed for dxil-spirv (log: build/dxil-spirv/cmake.log)"; }
    cmake --build "$bld" --target dxil-spirv-c-shared -j "$JOBS" >"$BUILD/dxil-spirv/build.log" 2>&1 \
        || { tail -n 30 "$BUILD/dxil-spirv/build.log" >&2; die "the dxil-spirv build failed (log: build/dxil-spirv/build.log)"; }
    rm -rf "$out"
    mkdir -p "$out" "$BUILD/licenses"
    cp -a "$bld"/libdxil-spirv-c-shared.so* "$out/"  # the library and its soname link
    cp "$src/LICENSE.MIT" "$BUILD/licenses/dxil-spirv-MIT.txt" 2>/dev/null || cp "$src"/LICENSE* "$BUILD/licenses/" 2>/dev/null || true
    printf '%s\n' "$rev" >"$BUILD/dxil-spirv/stamp"
}

# 5. larp's replacement shaders

larp_shaders() {  # build/larp-shaders/shaders, checked against LARP_SHADERS_TREE
    local dir="$BUILD/larp-shaders" repo="$BUILD/larp-shaders/repo" tree
    local patch="$ROOT/patches/larp-shaders/0001-bloom-guards.patch" stamp
    stamp="$LARP_SHADERS_TREE $(sha256sum <"$patch")"
    LARP_SHADERS_DIR="$dir/shaders"
    if [[ -f $dir/.complete && $(<"$dir/.complete") == "$stamp" && -d $LARP_SHADERS_DIR/replace ]]; then
        say "larp's replacement shaders: up to date"
        return
    fi
    rm -rf "$dir"
    mkdir -p "$dir"
    git init -q "$repo"
    if [[ -n ${LARP_SRC:-} ]]; then
        say "larp's replacement shaders: from $LARP_SRC (${LARP_COMMIT:0:8})"
        repo=$LARP_SRC
    else
        say "larp's replacement shaders: fetching ${LARP_COMMIT:0:8} from $LARP_URL"
        git -C "$repo" fetch -q --depth 1 "$LARP_URL" "$LARP_COMMIT" || die "could not fetch $LARP_COMMIT from $LARP_URL"
    fi
    tree=$(git -C "$repo" rev-parse "$LARP_COMMIT:shaders")
    [[ $tree == "$LARP_SHADERS_TREE" ]] || die "larp's shaders/ at ${LARP_COMMIT:0:8} is tree $tree, not the pinned $LARP_SHADERS_TREE"
    git -C "$repo" archive "$LARP_COMMIT" shaders | tar -x -C "$dir"
    patch --batch --forward --fuzz=0 --no-backup-if-mismatch -s -d "$dir" -p1 <"$patch" || die "shader patch does not apply"
    rm -rf "$dir/repo"
    printf '%s\n' "$stamp" >"$dir/.complete"
}

# 6. The DirectX Shader Compiler (larp's replacement shaders are compiled with it at build
# time; the title compiles a few shaders with its library at run time)

dxc() {
    local dir="$BUILD/dxc" out="$STAGE/lib/dxc"
    if [[ -n ${DXC:-} ]]; then
        [[ -x $DXC ]] || die "DXC=$DXC is not a program"
        local lib
        lib=$(cd -- "$(dirname -- "$DXC")/../lib" && pwd -P) || die "DXC=$DXC: no ../lib beside it"
        [[ -f $lib/libdxcompiler.so ]] || die "DXC=$DXC: no libdxcompiler.so in $lib"
        DXC_PROGRAM=$(realpath -- "$DXC") DXC_LIB=$lib
    else
        if [[ ! -f $dir/.complete ]]; then
            local tgz="$BUILD/dxc-$DXC_VERSION.tar.gz"
            if ! { [[ -f $tgz ]] && echo "$DXC_SHA256  $tgz" | sha256sum -c --status; }; then
                say "dxc: downloading the DirectX Shader Compiler $DXC_VERSION"
                curl -fsSL -o "$tgz.part" "$DXC_URL"
                echo "$DXC_SHA256  $tgz.part" | sha256sum -c --status || die "dxc $DXC_VERSION: checksum mismatch"
                mv "$tgz.part" "$tgz"
            fi
            rm -rf "$dir"
            mkdir -p "$dir"
            tar -xzf "$tgz" -C "$dir"
            touch "$dir/.complete"
        fi
        DXC_PROGRAM="$dir/bin/dxc" DXC_LIB="$dir/lib"
    fi
    mkdir -p "$out" "$BUILD/licenses"
    cp -L "$DXC_LIB/libdxcompiler.so" "$out/"
    [[ -f $DXC_LIB/libdxil.so ]] && cp -L "$DXC_LIB/libdxil.so" "$out/"
    local l
    for l in "$(dirname -- "$DXC_LIB")"/LICENSE*; do
        [[ -f $l ]] && cp "$l" "$BUILD/licenses/dxc-$(basename -- "$l")"
    done
    say "dxc: $("$DXC_PROGRAM" --version 2>/dev/null | head -n 1 || echo "$DXC_PROGRAM")"
}

# Read the pinned objects, never the caller's working files. An SDK override
# can point inside a checkout (LARP_FSR_SDK normally ends in Kits/FidelityFX).
sdk_files() {
    local dest=$1 local_src=$2 url=$3 tag=$4 rev=$5; shift 5
    [[ -f $dest/.revision && $(<"$dest/.revision") == "$rev" ]] && return
    local work repo
    work=$(mktemp -d "$BUILD/sdk.XXXXXX")
    if [[ -n $local_src ]]; then
        repo=$(git -C "$local_src" rev-parse --show-toplevel) || die "not an SDK checkout: $local_src"
    else
        repo="$work/repo"
        git init -q "$repo"
        git -C "$repo" fetch -q --depth 1 "$url" "refs/tags/$tag"
        [[ $(git -C "$repo" rev-parse 'FETCH_HEAD^{commit}') == "$rev" ]] || die "unexpected commit for $tag"
    fi
    mkdir "$work/tree"
    git -C "$repo" archive "$rev" -- "$@" | tar -x -C "$work/tree"
    printf '%s\n' "$rev" >"$work/tree/.revision"
    rm -rf "$dest"
    mv "$work/tree" "$dest"
    rm -rf "$work"
}

upscaler_sdks() {
    say "DLSS v310.9.16 and FidelityFX SDK 2.4.0"
    sdk_files "$BUILD/dlss" "${LARP_DLSS_SDK:-}" https://github.com/NVIDIA/DLSS.git \
        v310.9.16 "$DLSS_REV" include lib/Linux_x86_64/libnvsdk_ngx.a lib/Linux_x86_64/rel LICENSE.txt
    sdk_files "$BUILD/fsr" "${LARP_FSR_SDK:-}" https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK.git \
        v2.4.0 "$FSR_REV" Kits/FidelityFX/{api,backend/vk,upscalers,docs/license.md} 3rdpartynotice.md
    export LARP_DLSS_SDK="$BUILD/dlss" LARP_FSR_SDK="$BUILD/fsr/Kits/FidelityFX"
    export DXC="$DXC_PROGRAM"
    "$DXC" --version >/dev/null || die "the FSR shader compiler failed to start"
    cp "$LARP_DLSS_SDK/LICENSE.txt" "$BUILD/licenses/NVIDIA-RTX-SDK.txt"
    # The DLSS feature libraries (SR/FG/RR) the runner loads at runtime. Bundled so DLSS works
    # without a system model folder (the Linux driver installs none). The launcher points
    # LARP_DLSS_PATH at lib/dlss. DLSS 5's nvngx_dlssnr.dll is NOT here: a user drop-in.
    mkdir -p "$STAGE/lib/dlss"
    cp "$LARP_DLSS_SDK"/lib/Linux_x86_64/rel/libnvidia-ngx-dlss*.so.* "$STAGE/lib/dlss/"
    cp "$LARP_FSR_SDK/docs/license.md" "$BUILD/licenses/FidelityFX-SDK.md"
    cp "$BUILD/fsr/3rdpartynotice.md" "$BUILD/licenses/FidelityFX-third-party.md"
    cp "$ROOT/larp-native/crates/larp-gpu/fsr-vk/LICENSE-AMD" "$BUILD/licenses/FSR3-MIT.txt"
    cp "$ROOT/larp-native/crates/larp-gpu/src/nis/LICENSE.txt" "$BUILD/licenses/NIS-MIT.txt"
}

fsr4() {
    local dest="$STAGE/lib/fsr4" assets=${LARP_FSR4_ASSETS:-} list="$BUILD/fsr4-assets.sha256"
    cmake -G Ninja -S "$ROOT/fsr4-sidecar" -B "$BUILD/fsr4-sidecar" -DCMAKE_BUILD_TYPE=Release
    cmake --build "$BUILD/fsr4-sidecar" --parallel "$JOBS"
    ctest --test-dir "$BUILD/fsr4-sidecar" --output-on-failure
    mkdir -p "$dest"
    install -m755 "$BUILD/fsr4-sidecar/liblarp_fsr4.so" "$dest/"
    python3 -I "$ROOT/scripts/fsr4-assets.py" >"$list"
    install -m644 "$list" "$dest/assets.sha256"
    rm -rf "$dest/assets"
    if [[ -n $assets ]]; then
        local sum path
        while read -r sum path; do
            install -Dm644 "$assets/$path" "$dest/assets/$path"
        done <"$list"
        (cd "$dest/assets" && sha256sum --quiet -c ../assets.sha256)
    else
        say "No prepared model assets: FSR 4 (experimental) needs assets from the release."
    fi
    cp "$ROOT/fsr4-sidecar/LICENSE" "$BUILD/licenses/fsr4-sidecar-GPL-3.0.txt"
    cp "$ROOT"/licenses/AMD-FidelityFX-SDK-*.md "$BUILD/licenses/"
}

# 6b. The vkx renderer (direct Vulkan), a static archive nativ64-vkx links.

vkx() {
    local bld="$BUILD/vkx-native"
    say "vkx: libvkx.a (clang, NGX from the DLSS SDK)"
    cmake -S "$ROOT/vkx-native" -B "$bld" -G Ninja \
        -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ -DCMAKE_BUILD_TYPE=Release \
        -DVKX_DLSS_SDK_DIR="$BUILD/dlss"
    cmake --build "$bld" --target vkx --parallel "$JOBS"
}

# The custom shader pack (the donated renderer's built shaders). Without it vkx translates every
# program itself; with it the glass and the rest draw as played. A build-time path, never game files.
vkx_shaders() {
    local src=${NATIV64_VKX_SHADERS:-} dest="$STAGE/lib/vkx-shaders" n
    if [[ -z $src ]]; then
        say "No custom shader pack (NATIV64_VKX_SHADERS): vkx translates every program itself."
        return
    fi
    n=$(find -L "$src" -maxdepth 1 -name '*.spv' | wc -l)
    ((n > 0)) || die "NATIV64_VKX_SHADERS=$src has no .spv files"
    mkdir -p "$dest"
    find -L "$src" -maxdepth 1 -type f \( -name '*.spv' -o -name '*.desc' -o -name '*.meta' \) \
        -exec cp -t "$dest/" -- {} +
    say "custom shaders: $n programs staged in lib/vkx-shaders"
}

# 7. nativ64-run

cargo_config() {  # cargo_config <file> <cfg> <rpath...>: rustflags and build variables
    local file=$1 cfg=$2; shift 2
    local cargo_home=${CARGO_HOME:-$HOME/.cargo} r flags
    flags="\"--cfg\", \"$cfg\""
    for r in "$@"; do flags+=", \"-C\", \"link-arg=-Wl,--disable-new-dtags,-rpath,$r\""; done
    # No path of this machine in the binary: source paths are written relative to the tree.
    flags+=", \"--remap-path-prefix=$ROOT=.\", \"--remap-path-prefix=$cargo_home=cargo-home\""
    cat >"$file" <<EOF
# Written by build.sh.
[target.x86_64-unknown-linux-gnu]
rustflags = [$flags]

[env]
VKD3D_PROTON_LIB = "$BUILD/vkd3d/install-diag2/lib"
D3D12_LIB_DIR = "$BUILD/vkd3d/install-diag2/lib"
DXC = "$DXC_PROGRAM"
LARP_DXCOMPILER = "$DXC_LIB/libdxcompiler.so"
# larp's replacement shaders, fetched by larp_shaders.
LARP_SHADERS = "${LARP_SHADERS_DIR:-}"
# The replacement shaders are found beside the binary (run.sh also names them), so no build
# folder is compiled in.
NATIV64_LARP_SHADER_REPLACE_AS = ""
# The vkx renderer's static archive, built by vkx() from the vkx-native component.
VKX_NATIVE_LIB_DIR = "$BUILD/vkx-native"
EOF
}

# The binaries sit in the stage as in a checkout's target folder, where the launcher looks:
# nativ64/target/<tree>/release/nativ64-run. From there the libraries are at ../../../../lib.
RPATH_VKD3D='$ORIGIN/../../../../lib/vkd3d/prefix-diag2/lib'

# The launcher run from the checkout (nativ64/launcher) and its tests look for the binaries in
# nativ64/target/<tree>/release: a link to the staged one.
checkout_link() {
    mkdir -p "$ROOT/nativ64/target/$1/release"
    ln -sfn "$STAGE/nativ64/target/$1/release/nativ64-run" "$ROOT/nativ64/target/$1/release/nativ64-run"
}

larp() {
    local config="$BUILD/cargo-larp.toml" features tree
    cargo_config "$config" larp_linux_d3d12 "$RPATH_VKD3D"
    for tree in larp larp-diag; do
        [[ $tree == larp-diag && $WITH_DIAG == 0 ]] && continue
        features=larp,vkx,owner-durables
        [[ $tree == larp-diag ]] && features=larp-diagnostics
        say "nativ64-run ($features): cargo build -j $JOBS"
        (cd "$ROOT/nativ64" && cargo --config "$config" build --locked --release -j "$JOBS" \
            -p nativ64-loader --bin nativ64-run --features "$features" --target-dir "$TARGET/$tree")
        mkdir -p "$STAGE/nativ64/target/$tree/release"
        install -m 755 "$TARGET/$tree/release/nativ64-run" "$STAGE/nativ64/target/$tree/release/nativ64-run"
        checkout_link "$tree"
    done
    # larp's replacement shaders as nativ64-larp's build script compiled them.
    local made
    made=$(find "$TARGET/larp/release/build" -type d -path '*nativ64-larp*/out/shader-replace' -printf '%T@ %p\n' \
        | sort -rn | head -n 1 | cut -d' ' -f2-)
    [[ -n $made ]] || die "no compiled replacement shaders under $TARGET/larp"
    rm -rf "$STAGE/nativ64/target/shader-replace"
    cp -R "$made" "$STAGE/nativ64/target/shader-replace"
    say "replacement shaders: $(find "$STAGE/nativ64/target/shader-replace" -name '*.dxil' | wc -l) compiled"
}

# 8. The launcher, the run scripts and the licences

stage_rest() {
    local n="$STAGE/nativ64"
    # Do not carry retired binaries or loose crate data into a new package.
    local t
    for t in "$n"/target/*; do
        case ${t##*/} in larp|shader-replace) continue ;; larp-diag) [[ $WITH_DIAG == 1 ]] && continue ;; esac
        rm -rf "$t"
    done
    rm -rf "$n/crates" "$n/launcher.new"
    mkdir -p "$STAGE/scripts" "$STAGE/licenses"
    cp -R "$ROOT/nativ64/launcher" "$n/launcher.new"
    rm -rf "$n/launcher.new/tests"
    find "$n/launcher.new" -name __pycache__ -type d -prune -exec rm -rf {} +
    rm -rf "$n/launcher"
    mv "$n/launcher.new" "$n/launcher"
    install -m 755 "$ROOT/packaging/run.sh" "$STAGE/run.sh"
    # The overlay supplies it; a pre-add-ons checkout staged for comparison has none.
    cp "$ROOT/owned-addons.txt" "$STAGE/owned-addons.txt" 2>/dev/null || true
    install -m 755 "$ROOT/scripts/run-title.sh" "$STAGE/scripts/run-title.sh"
    cp "$ROOT/packaging/README.md" "$STAGE/README.md"
    cp "$ROOT/README.md" "$STAGE/GUIDE.md"
    cp "$ROOT/LICENSE" "$STAGE/LICENSE"
    cp "$ROOT/LICENSES.md" "$STAGE/LICENSES.md"
    cp "$ROOT/VERSION" "$STAGE/VERSION"
    cp "$ROOT/RELEASE-NOTES.md" "$STAGE/RELEASE-NOTES.md"
    cp "$ROOT/nativ64/LICENSE-MIT" "$STAGE/licenses/nativ64-MIT.txt"
    cp "$ROOT/nativ64/LICENSE-APACHE" "$STAGE/licenses/nativ64-Apache-2.0.txt"
    cp "$ROOT/nativ64/THIRD_PARTY.md" "$STAGE/licenses/nativ64-THIRD_PARTY.md"
    cp "$ROOT/larp-native/crates/larp-gpu/d3d12ma/NOTICES.txt" "$STAGE/licenses/D3D12MemoryAllocator-NOTICES.txt" 2>/dev/null || true
    cp "$BUILD"/licenses/* "$STAGE/licenses/" 2>/dev/null || true
}

main() {
    local cmd=build
    while [[ $# -gt 0 ]]; do
        case $1 in
            check) cmd=check; shift ;;
            --no-diagnostics) WITH_DIAG=0; shift ;;
            --vkd3d) [[ $# -ge 2 ]] || die "--vkd3d needs a list"; VKD3D_BUILDS=$2; shift 2 ;;
            --vkd3d=*) VKD3D_BUILDS=${1#--vkd3d=}; shift ;;
            -h|--help) sed -n '2,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
            *) die "unknown argument: $1 (see ./build.sh --help)" ;;
        esac
    done
    [[ $VKD3D_BUILDS == all ]] && VKD3D_BUILDS=player,diag2,diag2s,bigheap,v32-diag2,v32-bigheap
    [[ ,$VKD3D_BUILDS, == *,diag2,* ]] || VKD3D_BUILDS="diag2,$VKD3D_BUILDS"  # link fallback and diagnostics profiles
    check_tools
    if [[ $cmd == check ]]; then
        echo "build.sh: every tool is there"
        exit 0
    fi
    mkdir -p "$BUILD" "$STAGE"
    rust
    winrs
    local b
    IFS=, read -ra builds <<<"$VKD3D_BUILDS"
    for b in "${builds[@]}"; do vkd3d_build "$b"; done
    dxil_spirv
    larp_shaders
    dxc
    upscaler_sdks
    fsr4
    vkx
    larp
    vkx_shaders
    stage_rest
    say "staged in build/stage; start it with ./run.sh (./run.sh --self-check checks it without game files)"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then main "$@"; fi
