// vkx_hooks_test: the observation hooks without the title. The binder's primitives on synthetic bytes (unique match,
// a second match refused, decode through call/jcc/rip-relative operands), every rule's jump names a host function,
// and two stream handlers run through their real stubs from a synthetic guest frame whose every register, flag and
// xmm is checked (the harness is the shared port's, app/tests/test_game_events.cpp): stream.release_small_slab and
// stream.free_mip_block. Prints one PASS or FAIL line per check; exit 0 when all pass.
#include "game_events.h"
#include "gfx/gfx_abi.h"
#include "gfx/vk_swapchain_maint.h"
#include "guest_hook.h"
#include "patch_site.h"
#include "preset_overrides.h"
#include "vkx.h"
#include "../abi/vkx_start_diag.h"

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

extern "C" __attribute__((ms_abi)) void host_preset_overrides_on_applied(uint8_t*);
extern "C" int32_t vkx_hooks_test_find(const uint8_t*, size_t, const int16_t*, size_t, uint32_t*);
extern "C" int32_t vkx_hooks_test_decode(const uint8_t*, size_t, uint32_t, uint32_t*);
extern "C" int32_t vkx_hooks_test_functions(const char* groups);

namespace {
int failures = 0;
void check(const char* name, bool ok, const std::string& detail = "") {
    std::printf("%s %s%s%s\n", ok ? "PASS" : "FAIL", name, detail.empty() ? "" : ": ", detail.c_str());
    failures += !ok;
}

struct Xmm {
    uint64_t lo, hi;
    bool operator==(const Xmm& o) const { return lo == o.lo && hi == o.hi; }
};
struct RegState {
    uint64_t rax, rbx, rcx, rdx, rsi, rdi, rbp, rsp;
    uint64_t r8, r9, r10, r11, r12, r13, r14, r15;
    uint64_t rflags;
    uint64_t extra0, extra1;
    Xmm xmm[16];
};
void init_sentinels(RegState& s) {
    s = {};
    s.rax = 0x1111222233334444ull;
    s.rbx = 0x2222333344445555ull;
    s.rcx = 0x3333444455556666ull;
    s.rdx = 0x4444555566667777ull;
    s.rsi = 0x5555666677778888ull;
    s.rdi = 0x6666777788889999ull;
    s.rbp = 0x777788889999aaaaull;
    s.r8 = 0x88889999aaaabbbbull;
    s.r9 = 0x9999aaaabbbbccccull;
    s.r10 = 0xaaaabbbbccccddddull;
    s.r11 = 0xbbbbccccddddeeeeull;
    s.r12 = 0xccccddddeeeeffffull;
    s.r13 = 0xddddeeeeffff0001ull;
    s.r14 = 0xeeeeffff00010002ull;
    s.r15 = 0xffff000100020003ull;
    s.rflags = 0x8d5;
    for (int i = 0; i < 16; ++i)
        s.xmm[i] = {0x0101010101010101ull * uint64_t(i + 1), 0x1010101010101010ull * uint64_t(i + 1)};
}
} // namespace

extern "C" {
void* g_test_adapter = nullptr;
RegState* g_test_out = nullptr;
uint64_t g_test_entry_rsp = 0;
__attribute__((sysv_abi)) void test_run_jmp_site(const RegState* in, RegState* out, void* adapter);
void test_jmp_site_resume();
__attribute__((sysv_abi)) uint32_t test_mip_block(uint64_t va, uint32_t bytes, void* adapter);
void test_block_resume();
}

asm(R"(
    .text
    .globl test_mip_block
test_mip_block:
    push %rbx
    sub $32, %rsp
    mov %esi, %ebx
    jmp *%rdx
    .globl test_block_resume
test_block_resume:
    setne %al
    movzbl %al, %eax
    add $32, %rsp
    pop %rbx
    ret

.macro HOST_PROLOGUE
    push %rbx
    push %rbp
    push %r12
    push %r13
    push %r14
    push %r15
    sub $424, %rsp
    mov %rsi, g_test_out(%rip)
    mov %rdx, g_test_adapter(%rip)
    movups 152(%rdi), %xmm0
    movups 168(%rdi), %xmm1
    movups 184(%rdi), %xmm2
    movups 200(%rdi), %xmm3
    movups 216(%rdi), %xmm4
    movups 232(%rdi), %xmm5
    movups 248(%rdi), %xmm6
    movups 264(%rdi), %xmm7
    movups 280(%rdi), %xmm8
    movups 296(%rdi), %xmm9
    movups 312(%rdi), %xmm10
    movups 328(%rdi), %xmm11
    movups 344(%rdi), %xmm12
    movups 360(%rdi), %xmm13
    movups 376(%rdi), %xmm14
    movups 392(%rdi), %xmm15
    mov 128(%rdi), %rax
    and $0x8d5, %rax
    pushfq
    pop %rcx
    and $-0x8d6, %rcx
    or %rax, %rcx
    push %rcx
    popfq
    mov 0(%rdi), %rax
    mov 8(%rdi), %rbx
    mov 16(%rdi), %rcx
    mov 24(%rdi), %rdx
    mov 32(%rdi), %rsi
    mov 48(%rdi), %rbp
    mov 64(%rdi), %r8
    mov 72(%rdi), %r9
    mov 80(%rdi), %r10
    mov 88(%rdi), %r11
    mov 96(%rdi), %r12
    mov 104(%rdi), %r13
    mov 112(%rdi), %r14
    mov 120(%rdi), %r15
    mov 40(%rdi), %rdi
.endm

.macro CAPTURE_AND_EPILOGUE
    pushfq
    push %rax
    mov g_test_out(%rip), %rax
    mov %rbx, 8(%rax)
    mov %rcx, 16(%rax)
    mov %rdx, 24(%rax)
    mov %rsi, 32(%rax)
    mov %rdi, 40(%rax)
    mov %rbp, 48(%rax)
    mov %r8,  64(%rax)
    mov %r9,  72(%rax)
    mov %r10, 80(%rax)
    mov %r11, 88(%rax)
    mov %r12, 96(%rax)
    mov %r13, 104(%rax)
    mov %r14, 112(%rax)
    mov %r15, 120(%rax)
    movups %xmm0,  152(%rax)
    movups %xmm1,  168(%rax)
    movups %xmm2,  184(%rax)
    movups %xmm3,  200(%rax)
    movups %xmm4,  216(%rax)
    movups %xmm5,  232(%rax)
    movups %xmm6,  248(%rax)
    movups %xmm7,  264(%rax)
    movups %xmm8,  280(%rax)
    movups %xmm9,  296(%rax)
    movups %xmm10, 312(%rax)
    movups %xmm11, 328(%rax)
    movups %xmm12, 344(%rax)
    movups %xmm13, 360(%rax)
    movups %xmm14, 376(%rax)
    movups %xmm15, 392(%rax)
    pop %rcx
    mov %rcx, 0(%rax)
    pop %rcx
    mov %rcx, 128(%rax)
    mov %rsp, 56(%rax)
    add $424, %rsp
    pop %r15
    pop %r14
    pop %r13
    pop %r12
    pop %rbp
    pop %rbx
    ret
.endm

    .p2align 4
    .globl test_run_jmp_site
test_run_jmp_site:
    HOST_PROLOGUE
    mov %rsp, g_test_entry_rsp(%rip)
    jmp *g_test_adapter(%rip)

    .p2align 4
    .globl test_jmp_site_resume
test_jmp_site_resume:
    CAPTURE_AND_EPILOGUE
)");

namespace {

void binder_checks() {
    // Unique match on the longest fixed run, a wildcard honoured, a second match refused.
    std::vector<uint8_t> text(0x4000, 0x90);
    const uint8_t sig[] = {0x48, 0x8b, 0x05, 0x11, 0x22, 0x33, 0x44, 0xe8, 0xaa, 0xbb, 0xcc, 0xdd, 0xc3};
    std::copy(std::begin(sig), std::end(sig), text.begin() + 0x1234);
    const int16_t pat[] = {0x48, 0x8b, 0x05, -1, -1, -1, -1, 0xe8, -1, -1, -1, -1, 0xc3};
    uint32_t rva = 0;
    check("binder_unique_match", vkx_hooks_test_find(text.data(), text.size(), pat, 13, &rva) == 1 &&
                                     rva == 0x1000 + 0x1234);
    std::copy(std::begin(sig), std::end(sig), text.begin() + 0x3000);
    check("binder_refuses_two_matches", vkx_hooks_test_find(text.data(), text.size(), pat, 13, &rva) == 0);
    const int16_t none[] = {0x0f, 0x0b, 0xcc, 0xcc};
    check("binder_refuses_no_match", vkx_hooks_test_find(text.data(), text.size(), none, 4, &rva) == 0);
    // Decode: rip-relative mov (target = next instruction + disp), call rel32, jcc rel8, jcc rel32, a cmp with imm8.
    uint32_t t = 0;
    const uint8_t mov[] = {0x48, 0x8b, 0x05, 0x10, 0x00, 0x00, 0x00};
    check("decode_rip_relative_mov", vkx_hooks_test_decode(mov, sizeof mov, 0x2000, &t) == 1 && t == 0x2000 + 7 + 0x10);
    const uint8_t call[] = {0xe8, 0xfb, 0xff, 0xff, 0xff};
    check("decode_call_rel32", vkx_hooks_test_decode(call, sizeof call, 0x3000, &t) == 1 && t == 0x3000);
    const uint8_t jne8[] = {0x75, 0x05};
    check("decode_jcc_rel8", vkx_hooks_test_decode(jne8, sizeof jne8, 0x100, &t) == 1 && t == 0x107);
    const uint8_t je32[] = {0x0f, 0x84, 0x00, 0x01, 0x00, 0x00};
    check("decode_jcc_rel32", vkx_hooks_test_decode(je32, sizeof je32, 0x100, &t) == 1 && t == 0x206);
    const uint8_t cmp[] = {0x83, 0x3d, 0x20, 0x00, 0x00, 0x00, 0x01}; // cmp dword [rip+0x20], 1
    check("decode_rip_relative_with_imm8", vkx_hooks_test_decode(cmp, sizeof cmp, 0x500, &t) == 1 && t == 0x527);
    const uint8_t reg[] = {0x48, 0x89, 0xc3}; // mov rbx, rax: no address
    check("decode_refuses_register_operand", vkx_hooks_test_decode(reg, sizeof reg, 0, &t) == 0);
    check("every_stream_jump_names_a_host_function", vkx_hooks_test_functions("stream") == 0);
    check("every_memory_jump_names_a_host_function", vkx_hooks_test_functions("memory") == 0);
    check("every_ported_graphics_jump_names_a_host_function", vkx_hooks_test_functions("graphics") == 0);
    check("every_timing_jump_names_a_host_function", vkx_hooks_test_functions("timing") == 0);
}

// 0.17: the per-setting overrides parse at bind (-2 and why), before the image is looked at (-1: no PE here).
void preset_fields_checks() {
    VkxHookSwitches sw{sizeof(VkxHookSwitches)};
    vkx_hooks_default_switches(&sw);
    check("default_fov_scale_is_100", sw.fov_scale_pct == 100 && sw.fps_limit == 0 && !sw.preset_fields);
    const auto bind = [&](const char* fields) {
        sw.preset_fields = fields;
        return vkx_hooks_bind(nullptr, 0, "graphics", &sw);
    };
    check("preset_fields_accepts_known_settings",
          bind("motion_blur=off,sharpen=on,lod_scale=125,gi_quality=high,rt_shadows=off") == -1 &&
              std::string(vkx_hooks_switches_error()).empty());
    check("preset_fields_accepts_empty", bind("") == -1);
    check("preset_fields_refuses_unknown_key", bind("bloom=off") == -2 &&
                                                   std::string(vkx_hooks_switches_error()).find("bloom") !=
                                                       std::string::npos);
    check("preset_fields_refuses_unknown_value", bind("motion_blur=high") == -2);
    check("preset_fields_refuses_lod_out_of_range", bind("lod_scale=500") == -2);
    check("preset_fields_refuses_no_equals", bind("sharpen") == -2);
}

// The interface plane at native display sizes (preset_overrides.h): asked for at every size but 3840x2160, with the
// UI pool sized for its two 3840x2160 buffers and two targets at the display's size.
void interface_plane_checks() {
    using namespace host::app;
    using namespace host::gfx;
    D3D12XboxPresentPlaneParams planes[2]{};
    check("present_sdr_picture_first", present_picture_plane(2, planes) == 0);
    planes[1].color_space = 0xc;
    check("present_hdr_picture_second", present_picture_plane(2, planes) == 1 && present_picture_plane(1, planes) == 0);
    planes[0].color_space = 0xc;
    planes[1].color_space = 0;
    check("present_hdr_picture_first", present_picture_plane(2, planes) == 0);
    const auto wide = fit_aspect_rect(3840, 2160, 0, 0, 5120, 1440);
    check("interface_5120_fits_centered", wide.x0 == 1280 && wide.x1 == 3840 && wide.y0 == 0 && wide.y1 == 1440);
    check("interface_plane_wanted_but_at_4k", interface_plane_wanted(3440, 1440) && interface_plane_wanted(2560, 1440) &&
                                                  interface_plane_wanted(1920, 1080) &&
                                                  !interface_plane_wanted(3840, 2160) && !interface_plane_wanted(0, 0));
    // The console's own sizes: 64 MiB is two 3840x2160 targets, 82 MiB (Series S) adds two 1920x1080 ones.
    check("interface_plane_pool_matches_the_console", interface_plane_ui_pool_bytes(1920, 1080) == 0x5200000u &&
                                                          interface_plane_ui_pool_bytes(3840, 2160) == 0x8000000u &&
                                                          interface_plane_ui_pool_bytes(3440, 1440) == 0x6a00000u &&
                                                          interface_plane_ui_pool_bytes(2560, 1440) == 94u << 20 &&
                                                          interface_plane_ui_pool_bytes(5120, 1440) == 124u << 20);
    auto settings = [](uint32_t w, uint32_t h, uint8_t* fw) {
        PresetOverrideConfig cfg;
        cfg.display_width = w;
        cfg.display_height = h;
        cfg.interface_plane = true;
        std::memset(fw, 0xee, 0x1000);
        preset_overrides_apply_to_struct(fw, cfg);
    };
    auto u32 = [](const uint8_t* fw, size_t at) {
        uint32_t v = 0;
        std::memcpy(&v, fw + at, 4);
        return v;
    };
    using namespace fw_settings_offset;
    static uint8_t fw[0x1000];
    settings(3440, 1440, fw);
    const bool plane = fw[kUiOverlay] == 1 && u32(fw, kUiOverlayWidth) == 3840u && u32(fw, kUiOverlayHeight) == 2160u &&
                       u32(fw, kResolutionWidth) == 3440u && u32(fw, kResolutionHeight) == 1440u;
    settings(3840, 2160, fw);
    const bool at_4k = fw[kUiOverlay] == 0 && u32(fw, kUiOverlayWidth) == 0xeeeeeeeeu &&
                       u32(fw, kResolutionWidth) == 3840u;
    check("interface_plane_settings", plane && at_4k);
}

// A single synthetic .text section. Exercise the real binder and finish path, including a host that
// declines the budget writes after a successful match. No stub or image code runs.
void interface_budget_checks() {
    using namespace host::app::fw_settings_offset;
    constexpr uint32_t budget = 0x700, pool = budget - 0x1cf;
    constexpr uint8_t sizes[] = {0xb8, 0, 0, 0x20, 5, 0xb9, 0, 0, 0, 4, 0x48, 0x8d, 0x15, 1, 2, 3, 4,
                                 0x49, 0x89, 0xf8, 0x48, 0x0f, 0x45, 0xc8, 0x48, 0x89, 0x4f, 8};
    constexpr uint8_t slack[] = {72, 139, 68, 36, 120, 72, 43, 68, 36, 112, 72, 3, 5, 1, 2, 3, 4,
                                 72, 61, 255, 255, 31, 0, 118, 1, 204};
    constexpr uint8_t preset[] = {73, 139, 87, 8, 72, 137, 241, 73, 137, 192, 73, 137, 249, 198, 68, 36, 32, 0,
                                  232, 225, 141, 48, 2, 72, 139, 124, 36, 64, 137, 198, 235, 2, 49, 246, 76, 137, 116, 36, 40};
    VkxHookSwitches sw{sizeof(sw)};
    vkx_hooks_default_switches(&sw);
    sw.display_width = 2560;
    sw.display_height = 1440;
    auto run = [&](std::initializer_list<uint32_t> offsets, bool extended, bool place = true) {
        uint8_t pe[0x1000]{};
        auto put = [&](size_t at, uint32_t v) { std::memcpy(pe + at, &v, 4); };
        put(0, 0x5a4d);
        put(0x3c, 0x80);
        put(0x80, 0x4550);
        put(0x86, 1);
        std::memcpy(pe + 0x98, ".text", 5);
        put(0x98 + 12, 0x100);
        put(0x98 + 16, sizeof(pe) - 0x100);
        put(0x98 + 20, 0x100);
        std::memcpy(pe + budget, slack, sizeof slack);
        std::memcpy(pe + 0x900, preset, sizeof preset);
        for (auto off : offsets)
            std::memcpy(pe + off, sizes, sizeof sizes);
        const int n = vkx_hooks_bind(pe, sizeof pe, "graphics", &sw);
        bool budget_ok = false, preset_ok = false;
        for (int i = 0; i < n; ++i) {
            VkxHookSite site{sizeof(site)};
            if (vkx_hooks_site(i, &site) || !site.bound || !site.wanted)
                continue;
            if (!std::strcmp(site.name, "graphics.native-display-resolution"))
                preset_ok = vkx_hooks_applied(i, 0x140000000, 0x140000000, nullptr, 0) == 1;
            if (std::strcmp(site.name, "graphics.native-display-buffer-budget"))
                continue;
            auto write = [&](int k, uint32_t at, const char* bytes, size_t len) {
                const auto& w = site.writes[k];
                return w.rva == at && w.expect_len == len && !std::memcmp(w.expect, pe + at, len) &&
                       w.bytes_len == len && !std::memcmp(w.bytes, bytes, len);
            };
            budget_ok = site.write_count == (extended ? 3u : 1u) && write(0, budget + 23, "\x90\x90\x90", 3) &&
                        (!extended || (write(1, pool + 1, "\0\0\xe0\x05", 4) && write(2, pool + 6, "\0\0\xe0\x05", 4))) &&
                        (!place || vkx_hooks_applied(i, 0x140000000, 0x140000000, nullptr, 0) == 2);
        }
        if (!budget_ok || !preset_ok || vkx_hooks_finish(0x140000000, nullptr, 0))
            return false;
        uint8_t fw[0x1000];
        std::memset(fw, 0xee, sizeof fw);
        host_preset_overrides_on_applied(fw);
        return fw[kUiOverlay] == (extended && place) &&
               (extended && place ? fw[kUiOverlayWidth + 1] == 15 : fw[kUiOverlayWidth + 1] == 0xee);
    };
    check("interface_budget_three_writes", run({pool}, true));
    check("interface_budget_not_placed", run({pool}, true, false));
    check("interface_budget_missing", run({}, false));
    check("interface_budget_ambiguous", run({pool, pool + 64}, false));
    check("interface_budget_after_assert", run({budget + 64}, false));
    check("interface_budget_out_of_reach", run({budget - 0x401}, false));
    check("interface_plane_default_on", sw.interface_plane == 1 && VKX_ABI_MINOR >= 28);
    sw.interface_plane = 0;
    check("interface_budget_off_original_only", run({pool}, false));
    static_assert(offsetof(VkxHookSwitches, interface_plane) == 96 && sizeof(VkxHookSwitches) == 104);
    sw.struct_size = offsetof(VkxHookSwitches, interface_plane);
    sw.fov_scale_pct = 0;
    vkx_hooks_default_switches(&sw);
    check("interface_old_caller_canary", sw.interface_plane == 0 && sw.fov_scale_pct == 100);
    sw.display_width = 2560;
    sw.display_height = 1440;
    check("interface_old_caller_defaults_on", run({pool}, true));
    sw.struct_size = sizeof(sw);
    sw.interface_plane = 1;
    sw.display_width = 3840;
    sw.display_height = 2160;
    check("interface_budget_4k_original_only", run({pool}, false));
}

// The shared port's check (test_game_events.cpp 3c): physical entries (R14 >= RAX) retire [RCX, RCX + R9), virtual
// ones nothing; the replayed cmov selects the size, stored at rdi+0xbc20, with the stock flags; everything else kept.
void release_small_slab() {
    struct Ret {
        uint64_t va, bytes, seq;
    };
    static std::vector<Ret> rets;
    rets.clear();
    host::app::GameEventSink sink{};
    sink.retire_subpages = [](void*, uint64_t va, uint64_t bytes, uint64_t seq) noexcept {
        rets.push_back({va, bytes, seq});
    };
    host::app::game_events_set_sink(sink);
    host::app::game_events_reset_stats();
    host::app::game_events_bind_release_small_slab_for_test(reinterpret_cast<uint64_t>(&test_jmp_site_resume));
    static uint64_t alloc_ctx[0xbc30 / 8];
    auto run = [&](uint64_t r14, uint64_t rax, RegState& in, RegState& out) {
        init_sentinels(in);
        in.rdi = reinterpret_cast<uint64_t>(alloc_ctx);
        in.r14 = r14;
        in.rax = rax;
        in.rcx = 0x10005000300ull;
        in.rdx = 0x2a0;
        in.r9 = 0x300;
        alloc_ctx[0xbc20 / 8] = 0;
        test_run_jmp_site(&in, &out, host::app::game_events_release_small_slab_entry());
    };
    RegState in_p{}, out_p{}, in_v{}, out_v{};
    run(5, 2, in_p, out_p);
    const uint64_t rsp_p = g_test_entry_rsp, stored_p = alloc_ctx[0xbc20 / 8];
    const bool phys = rets.size() == 1 && rets[0].va == 0x10005000300ull && rets[0].bytes == 0x300 &&
                      out_p.rdx == 0x300 && stored_p == 0x300 && (out_p.rflags & 0x41u) == 0;
    run(1, 2, in_v, out_v);
    const uint64_t rsp_v = g_test_entry_rsp, stored_v = alloc_ctx[0xbc20 / 8];
    const bool virt = rets.size() == 1 && out_v.rdx == 0x2a0 && stored_v == 0x2a0 && (out_v.rflags & 0x41u) == 0x1u;
    auto same = [](const RegState& in, const RegState& out, uint64_t rsp) {
        bool xmm = true;
        for (int i = 0; i < 16; ++i)
            xmm &= in.xmm[i] == out.xmm[i];
        return xmm && out.rax == in.rax && out.rbx == in.rbx && out.rcx == in.rcx && out.rsi == in.rsi &&
               out.rdi == in.rdi && out.rbp == in.rbp && out.rsp == rsp && out.r8 == in.r8 && out.r9 == in.r9 &&
               out.r10 == in.r10 && out.r11 == in.r11 && out.r12 == in.r12 && out.r13 == in.r13 && out.r14 == in.r14 &&
               out.r15 == in.r15;
    };
    const auto st = host::app::game_events_stats();
    host::app::game_events_clear_sink();
    char d[160];
    std::snprintf(d, sizeof d, "phys=%d virt=%d regs=%d/%d calls=%llu", int(phys), int(virt),
                  int(same(in_p, out_p, rsp_p)), int(same(in_v, out_v, rsp_v)),
                  static_cast<unsigned long long>(st.small_slab_calls));
    check("release_small_slab_retires_physical_chunks_and_replays_size_select",
          phys && virt && same(in_p, out_p, rsp_p) && same(in_v, out_v, rsp_v) && st.small_slab_calls == 1 &&
              st.small_slab_bytes == 0x300,
          d);
}

// The shared port's check (test_game_events.cpp, mip block): the freed block's guest address and size reach the sink,
// and the replayed bucket test sets the flags the stock code branches on.
void free_mip_block() {
    struct Seen {
        uint64_t va = 0;
        uint32_t bytes = 0, calls = 0;
    } seen;
    host::app::GameEventSink sink{};
    sink.ctx = &seen;
    sink.free_mip_block = [](void* ctx, uint64_t va, uint32_t bytes) noexcept {
        auto& r = *static_cast<Seen*>(ctx);
        r.va = va;
        r.bytes = bytes;
        ++r.calls;
    };
    host::app::game_events_set_sink(sink);
    host::app::PatchSite site;
    site.resume = reinterpret_cast<uint64_t>(&test_block_resume);
    std::string unused;
    host::app::game_events_on_free_mip_block_applied(site, unused);
    bool ok = true;
    for (uint32_t bytes : {0x2000u, 0x10000u, 0x18000u, 0x40000u}) {
        const uint64_t va = 0x14001234000ull + bytes;
        const uint32_t slab = test_mip_block(va, bytes, host::app::game_events_free_mip_block_entry());
        ok &= seen.va == va && seen.bytes == bytes && slab == unsigned(bytes < 0x10000 || bytes == 0x18000);
    }
    host::app::game_events_clear_sink();
    check("free_mip_block_observes_guest_address_and_replays_bucket_selection", ok && seen.calls == 4);
}

void start_diagnostics_checks() {
    using host::gfx::BreadcrumbMode;
    VkxStartConfig start{};
    host::app::TranslatorConfig translator;
    auto config = [&] {
        translator = {};
        host::gfx::VkBackendConfig vk;
        if (!vkx::apply_start_diagnostics(start, vk, translator)) std::abort();
        return vk;
    };
    static_assert(offsetof(VkxStartConfig, checking) == 208 && offsetof(VkxStartConfig, diagnostics) == 216);
    static_assert(sizeof(VkxStartConfig) == 320 && offsetof(VkxDiagnostics, shader_hashes) == 40);
    start.struct_size = sizeof(start);
    auto vk = config();
    check("zeroed_start_keeps_list_without_checking", vk.diag.breadcrumb_mode == BreadcrumbMode::List &&
          !vk.memory_write_guard && !vk.fault.compact && !translator.sampler_faults);
    check("recording_probes_off", !vk.diag.draw_reemit && !vk.diag.late_draw_reset &&
          !vk.diag.no_compute_batch && !vk.diag.indirect_sentinel);
    for (uint32_t m = 1; m <= 0x400; m <<= 1) {
        start.diagnostics.recording_flags = m;
        auto one = config();
        check("one_recording_group", one.diag.draw_reemit == m && !one.diag.late_draw_reset &&
              !one.diag.no_compute_batch && !one.diag.indirect_sentinel);
    }
    start.diagnostics.recording_flags = 0xfff;
    vk = config();
    check("reported_late_reset", vk.diag.draw_reemit == 0x7ff && vk.diag.late_draw_reset);
    start.diagnostics.recording_flags = 0x37ff;
    vk = config();
    check("current_draw_and_compute_controls", vk.diag.draw_reemit == 0x7ff && !vk.diag.late_draw_reset &&
          vk.diag.no_compute_batch && vk.diag.indirect_sentinel);
    start.diagnostics.recording_flags = 0;
    start.breadcrumbs = VKX_BREADCRUMBS_OFF;
    check("start_can_disable_breadcrumbs", config().diag.breadcrumb_mode == BreadcrumbMode::Off);
    start.checking = 1;
    start.breadcrumbs = VKX_BREADCRUMBS_FULL;
    vk = config();
    check("start_selects_per_op_breadcrumbs", vk.diag.breadcrumb_mode == BreadcrumbMode::Full);
    check("start_enables_device_checking", !vk.use_explicit_memory_options && vk.memory_write_guard && vk.fault.compact);
    check("checking_translations_report_unwritten_samplers", translator.sampler_faults);
    start.capture_dir = "capture";
    start.capture_watch = "1920x1080:960,540:4";
    auto& d = start.diagnostics;
    d.fault_history = d.fault_checkpoints = d.sync_validation = d.log_probes = 1;
    d.first_frame = 2;
    d.frame_count = 9;
    d.busy_relative = 1;
    vk = config();
    check("startup_capture_keeps_watch", vk.capture_hotkey && vk.capture.frame_spec == "busy+2-10" &&
          vk.capture.watch_draws && vk.capture.watch_x == 960 && vk.capture.capture_images);
    check("start_forwards_gpu_diagnostics", vk.fault.history && vk.fault.checkpoints && vk.log_probes &&
          vk.enable_sync_validation && vk.fault.compact);
    d.shader_count = 2;
    d.shader_hashes[0] = 123;
    d.shader_hashes[1] = 456;
    d.packet_limit = 2;
    vk = config();
    check("packet_filters_and_budget", vk.capture.dispatch_packet && vk.capture.packet_max_dispatches == 2 &&
          !vk.capture.watch_draws && !vk.capture.capture_images && vk.capture.matches_focus_hash(123) &&
          vk.capture.builds_graphics_packet({789, 456}) && !vk.capture.builds_graphics_packet({789}));
    start.struct_size = 216;
    vk = config();
    check("v028_preserves_f7_only", vk.capture_hotkey && vk.capture.watch_draws && vk.capture.frame_spec.empty() &&
          !vk.capture.dispatch_packet && !vk.fault.history && !vk.enable_sync_validation && !vk.log_probes);
    start.struct_size = sizeof(start);
    auto refused = [&] {
        host::gfx::VkBackendConfig invalid;
        return !vkx::apply_start_diagnostics(start, invalid, translator);
    };
    d.recording_flags = 0x800;
    check("reject_late_without_full_mask", refused());
    d.recording_flags = 0x80000000u;
    check("reject_unknown_recording_bit", refused());
    d.recording_flags = 0;
    d.shader_count = 9;
    check("reject_oversize_focus", refused());
    d.shader_count = 2;
    d.shader_hashes[1] = 123;
    check("reject_duplicate_focus", refused());
    d.shader_hashes[1] = 0;
    check("reject_zero_focus", refused());
    d.shader_count = 1;
    start.capture_dir = nullptr;
    check("reject_packet_without_directory", refused());
    start.struct_size = offsetof(VkxStartConfig, checking);
    vk = config();
    check("old_start_ignores_diagnostic_tail", vk.diag.breadcrumb_mode == BreadcrumbMode::List &&
          !vk.memory_write_guard && !vk.fault.compact && !translator.sampler_faults);
}

} // namespace

int main() {
    start_diagnostics_checks();
    host::app::guest_hook_configure();
    binder_checks();
    preset_fields_checks();
    interface_plane_checks();
    interface_budget_checks();
    release_small_slab();
    free_mip_block();
    std::printf("%s: %d failed\n", failures ? "FAIL" : "PASS", failures);
    return failures ? 1 : 0;
}
