#!/usr/bin/env bash
# Run from any directory. The optional comparison uses the original D3D12 test clients.
set -euo pipefail
cd "$(dirname "$0")/../.."
# VICTORY_VK_TARGET: another target directory (default target-vk).
target="${VICTORY_VK_TARGET:-$PWD/target-vk}"
export VICTORY_DXIL_SPIRV_SOURCE="${VICTORY_DXIL_SPIRV_SOURCE:-$HOME/.local/state/nativ64-launcher/vkd3d-native/src-diag2/subprojects/dxil-spirv}"
export VICTORY_DXIL_SPIRV_BUILD="$target/dxil-spirv"
export VKD3D_SHADER_CACHE_PATH="$target/vkd3d-cache"
export VKD3D_FILTER_DEVICE_NAME="${VICTORY_VK_DEVICE:-}"
export LD_LIBRARY_PATH="$VICTORY_DXIL_SPIRV_BUILD${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
unset WAYLAND_DISPLAY DISPLAY
mkdir -p "$VKD3D_SHADER_CACHE_PATH"
nice -n 19 cmake -S "$VICTORY_DXIL_SPIRV_SOURCE" -B "$VICTORY_DXIL_SPIRV_BUILD" -G Ninja \
    -DDXIL_SPIRV_CLI=OFF -DCMAKE_BUILD_TYPE=Release
nice -n 19 cmake --build "$VICTORY_DXIL_SPIRV_BUILD" --target dxil-spirv-c-shared -j 8

case "${1:-}" in
    "")
        # Keep the registry patches, without the Linux D3D12 cfg or linker flags.
        export CARGO_ENCODED_RUSTFLAGS=""
        features=dxil
        target="$target/native-only"
        ;;
    --compare)
        features=compare
        ;;
    *)
        echo "usage: bash crates/victory-vulkan/test-host.sh [--compare]" >&2
        exit 2
        ;;
esac
exec nice -n 19 cargo --config linux-native.toml test --locked --offline -j 8 \
    --target-dir "$target" -p victory-vulkan --features "$features" --test host
