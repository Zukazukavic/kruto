#pragma once

#include "app/host_config.h"
#include "gfx/vk_pipeline_types.h"
#include "vkx.h"

#include <algorithm>
#include <cstdio>

namespace vkx {
inline bool apply_start_diagnostics(const VkxStartConfig& start, host::gfx::VkBackendConfig& vk,
                                    host::app::TranslatorConfig& translator) {
    if (start.struct_size >= offsetof(VkxStartConfig, checking) + sizeof(start.checking) && start.checking) {
        // vkx_start uses the convenience memory options, not an explicit memory::Options.
        vk.memory_write_guard = true;
        vk.fault.compact = true;
        translator.sampler_faults = true;
    }
    if (start.struct_size >= offsetof(VkxStartConfig, breadcrumbs) + sizeof(start.breadcrumbs)) {
        using host::gfx::BreadcrumbMode;
        vk.diag.breadcrumb_mode = start.breadcrumbs == VKX_BREADCRUMBS_FULL ? BreadcrumbMode::Full
                                : start.breadcrumbs == VKX_BREADCRUMBS_OFF  ? BreadcrumbMode::Off
                                                                            : BreadcrumbMode::List;
    }
    if (start.struct_size >= offsetof(VkxStartConfig, capture_watch) + sizeof(start.capture_watch) &&
        start.capture_dir && start.capture_dir[0]) {
        host::gfx::FrameCaptureConfig& fc = vk.capture;
        fc.dir = start.capture_dir;
        fc.frame_spec.clear(); // F7 unless a range is requested
        fc.raw_mode = 2;       // stats and previews, no raw dumps
        if (start.capture_watch && start.capture_watch[0]) {
            unsigned ww = 0, wh = 0, wx = 0, wy = 0, wr = 8;
            if (std::sscanf(start.capture_watch, "%ux%u:%u,%u:%u", &ww, &wh, &wx, &wy, &wr) >= 4 && ww && wh &&
                wx < ww && wy < wh) {
                fc.watch_w = ww;
                fc.watch_h = wh;
                fc.watch_x = wx;
                fc.watch_y = wy;
                fc.watch_radius = std::min(wr, 64u);
                fc.watch_draws = true;
            }
        }
        vk.capture_hotkey = true;
    }
    if (start.struct_size < offsetof(VkxStartConfig, diagnostics) + sizeof(start.diagnostics))
        return true;
    const auto& d = start.diagnostics;
    vk.fault.history = d.fault_history != 0;
    vk.fault.checkpoints = d.fault_checkpoints != 0;
    vk.enable_sync_validation = d.sync_validation != 0;
    vk.log_probes = d.log_probes != 0;
    if (d.recording_flags & ~0x3fffu)
        return false;
    vk.diag.draw_reemit = d.recording_flags & 0x7ffu;
    vk.diag.late_draw_reset = (d.recording_flags & 0x800u) != 0;
    if (vk.diag.late_draw_reset && vk.diag.draw_reemit != 0x7ffu)
        return false;
    vk.diag.no_compute_batch = (d.recording_flags & 0x1000u) != 0;
    vk.diag.indirect_sentinel = (d.recording_flags & 0x2000u) != 0;
    auto& fc = vk.capture;
    if (!d.frame_count && !d.shader_count)
        return true;
    // Never let an invalid filter turn into an unrestricted capture.
    if (fc.dir.empty() || d.shader_count > 8 || d.packet_limit > 4 ||
        d.frame_count > (d.shader_count ? 900u : 60u))
        return false;
    if (d.frame_count) {
        fc.frame_spec = (d.busy_relative ? "busy+" : "") + std::to_string(d.first_frame) + "-" +
                        std::to_string(uint64_t(d.first_frame) + d.frame_count - 1);
    }
    if (d.shader_count) {
        for (uint32_t i = 0; i < d.shader_count; ++i) {
            const auto h = d.shader_hashes[i];
            if (!h || fc.matches_focus_hash(h))
                return false;
            fc.focus_shaders.push_back(h);
        }
        fc.focus_shader = fc.focus_shaders.front();
        fc.packet_max_dispatches = std::max(1u, d.packet_limit);
        fc.dispatch_packet = true;
        fc.capture_images = false;
        fc.watch_draws = false;
        fc.watch_w = fc.watch_h = 0;
    }
    return true;
}
} // namespace vkx
