#pragma once

#include "app/host_config.h"
#include "gfx/vk_pipeline_types.h"
#include "vkx.h"

namespace vkx {
inline void apply_start_diagnostics(const VkxStartConfig& start, host::gfx::VkBackendConfig& vk,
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
}
} // namespace vkx
