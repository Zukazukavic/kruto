#pragma once
// Unified whole-function C++ replacements and minimal startup-splash trampoline for native ultrawide
// (21:9 / 32:9) 3D + 2D UI layout patches (`native/mods/patches/graphics.ultrawide-*.toml`).
//
// All dynamic resolution parameters live in one tear-free atomic UltrawideLayoutConfig updated by
// ultrawide_layout_configure(display_w, display_h) — supporting dynamic window resize without re-patching .text.

#include <cstdint>
#include <string>

namespace host::app {

struct PatchSite;

struct UltrawideLayoutConfig {
    bool active = false;                 // true when is_ultrawide_resolution(display_w, display_h)
    bool interface_plane = false;        // separate 4K UI buffer enabled at hook placement
    uint32_t display_w = 0;              // full native display width (e.g. 2560, 3440, 5120)
    uint32_t display_h = 0;              // full native display height (e.g. 1080, 1440)
    uint32_t pillar_left = 0;            // centered 16:9 left edge in pixels (e.g. 320, 440, 1280)
    uint32_t pillar_right = 0;           // centered 16:9 right edge in pixels (e.g. 2240, 3000, 3840)
    uint32_t safezone_w = 0;             // pillar_right - pillar_left (16:9 safezone width, e.g. 1920, 2560)
    float display_aspect = 16.0f / 9.0f; // float(double(display_w) / double(display_h))
    float ndc_x_scale = 1.0f;            // (16/9) / (W/H) for startup splash NDC X bounds
};

bool is_ultrawide_resolution(uint32_t width, uint32_t height) noexcept;
void compute_ultrawide_16_9_pillarbox(uint32_t width, uint32_t height, uint32_t& out_left, uint32_t& out_right,
                                      float& out_ndc_x_scale) noexcept;

void ultrawide_layout_configure(uint32_t display_w, uint32_t display_h, bool interface_plane = false) noexcept;
UltrawideLayoutConfig ultrawide_layout_config() noexcept;

// CodePatchFunction entry points & on_applied binders (view.cpp kPatchFunctions).
void* ultrawide_aspect_ratio_entry() noexcept;

void* ultrawide_ui_safezone_entry() noexcept;
bool ultrawide_ui_safezone_on_applied(const PatchSite& site, std::string& err);

void* ultrawide_ui_safezone_panel_entry() noexcept;
bool ultrawide_ui_safezone_panel_on_applied(const PatchSite& site, std::string& err);

void* ultrawide_scaleform_viewport_entry() noexcept;
bool ultrawide_scaleform_viewport_on_applied(const PatchSite& site, std::string& err);

void* ultrawide_scaleform_scalemode_entry() noexcept;
bool ultrawide_scaleform_scalemode_on_applied(const PatchSite& site, std::string& err);

void* ultrawide_bink_ortho_entry() noexcept;
bool ultrawide_bink_ortho_on_applied(const PatchSite& site, std::string& err);

void* ultrawide_startup_splash_entry() noexcept;
bool ultrawide_startup_splash_on_applied(const PatchSite& site, std::string& err);

// Direct target binding for offline unit tests (no game code runs).
struct UltrawideLayoutTestTargets {
    uint64_t compute_display_rect = 0;     // sub_144f21f20
    uint64_t resolve_render_service = 0;   // fwuiControl_ResolveMapRenderService (0x144f21cc0)
    uint64_t render_service_ptr = 0;       // &g_uiMap_RenderService (0x14999abb0)
    uint64_t query_render_service = 0;     // sub_144f21d60
    uint64_t get_display_rect = 0;         // fwuiDisplayInfo_GetDisplayRect (0x144f21e60)
    uint64_t sf_clear_dirty = 0;           // sub_1413cbc10
    uint64_t bink_get_rect = 0;            // sub_1458c8950
    uint64_t grc_viewport_construct = 0;   // grcViewport_Construct (0x1451d17a0)
    uint64_t grc_viewport_ortho = 0;       // grcViewport_Orthographic (0x145432060)
    uint64_t grc_viewport_set_current = 0; // grcViewport_SetCurrent (0x145003f30)
    uint64_t bink_get_movie = 0;           // sub_1425d7320
    uint64_t bink_draw_quad = 0;           // sub_143a1b860
    uint64_t startup_splash_resume = 0;    // 0x14225845a
};

void ultrawide_layout_bind_for_test(const UltrawideLayoutTestTargets& t) noexcept;

} // namespace host::app

extern "C" {
// Whole-function ms_abi replacements (jumped to directly from guest function prologues).
float __attribute__((ms_abi)) ultrawide_get_display_aspect();
void __attribute__((ms_abi)) ultrawide_get_display_rect(void* self, int32_t* out_left, int32_t* out_top,
                                                        int32_t* out_right, int32_t* out_bottom);
void __attribute__((ms_abi)) ultrawide_safezone_layout_children(uint8_t* self, const void* cb);
void __attribute__((ms_abi)) ultrawide_scaleform_init_viewport(uint8_t* out_vp, uint32_t param2);
void __attribute__((ms_abi)) ultrawide_scaleform_apply_viewport(uint8_t* self);
void __attribute__((ms_abi)) ultrawide_bink_draw_movie(uint8_t* cmd);

// Startup splash quad helper invoked by ultrawide_startup_splash_stub (ultrawide_layout_stubs.S).
void __attribute__((ms_abi)) ultrawide_adjust_splash_quad(float* verts);
void ultrawide_startup_splash_stub();
}
