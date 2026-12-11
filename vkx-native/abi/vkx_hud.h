// Inside the library: the performance HUD's feed (abi/vkx_hud.cpp).
#pragma once
#include <cstdint>

namespace host::gfx {
class VkDeviceContext;
}

namespace vkx {
// The level (VKX_HUD_*) and corner (VKX_HUD_TOP_LEFT..) the HUD starts at, and whether the compile notice shows.
void hud_configure(uint32_t level, uint32_t corner, bool compile_notice);
// F9 on vkx's window: off, the frame rate, frame timing, everything, off.
void hud_next_level();
// Puts the HUD on `dev`'s presents.
void hud_attach(host::gfx::VkDeviceContext& dev);
} // namespace vkx
