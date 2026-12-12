#include <SDL3/SDL.h>
#include <SDL3/SDL_vulkan.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <map>
#include <set>
#include <utility>

#include "gfx/d3d12_xs_internal.h"
#include "gfx/desc/pipeline_desc.h"
#include "gfx/memory/card_lock.h"
#include "gfx/memory/heavy_compile_lock.h"
#include "gfx/memory/unmap_ranges.h"
#include "gfx/root_binding.h"
#include "gfx/runtime_invariants.h"
#include "gfx/vk_backend.h"
#include "gfx/vk_present_state.h"
#include "gfx/xg_layout.h"
#include "mem/xmem.h"
#include "os/file.h"

namespace host::gfx {

bool fullscreen_configure_pending(bool has_fullscreen_flag, int32_t window_pixel_w, int32_t window_pixel_h,
                                  uint32_t display_mode_w, uint32_t display_mode_h, uint32_t initial_w,
                                  uint32_t initial_h) noexcept;
VkExtent2D resolve_initial_window_pixel_extent(bool visible, bool fullscreen, int32_t window_pixel_w,
                                               int32_t window_pixel_h, uint32_t display_mode_w, uint32_t display_mode_h,
                                               uint32_t config_w, uint32_t config_h) noexcept;
bool surface_extent_is_zero(const VkSurfaceCapabilitiesKHR& caps) noexcept;
VkExtent2D resolve_surface_target_extent(const VkSurfaceCapabilitiesKHR& caps, uint32_t window_pixel_w,
                                         uint32_t window_pixel_h, uint32_t fallback_w, uint32_t fallback_h) noexcept;

namespace {

bool has_layer(const char* name) {
    uint32_t n = 0;
    vkEnumerateInstanceLayerProperties(&n, nullptr);
    std::vector<VkLayerProperties> v(n);
    vkEnumerateInstanceLayerProperties(&n, v.data());
    for (auto& l : v)
        if (!std::strcmp(l.layerName, name))
            return true;
    return false;
}

bool has_device_extension(VkPhysicalDevice pd, const char* name) {
    uint32_t n = 0;
    vkEnumerateDeviceExtensionProperties(pd, nullptr, &n, nullptr);
    std::vector<VkExtensionProperties> v(n);
    vkEnumerateDeviceExtensionProperties(pd, nullptr, &n, v.data());
    for (auto& e : v)
        if (!std::strcmp(e.extensionName, name))
            return true;
    return false;
}

bool has_instance_extension(const char* name) {
    uint32_t n = 0;
    vkEnumerateInstanceExtensionProperties(nullptr, &n, nullptr);
    std::vector<VkExtensionProperties> v(n);
    vkEnumerateInstanceExtensionProperties(nullptr, &n, v.data());
    for (auto& e : v)
        if (!std::strcmp(e.extensionName, name))
            return true;
    return false;
}

bool has_layer_instance_extension(const char* layer, const char* name) {
    uint32_t n = 0;
    vkEnumerateInstanceExtensionProperties(layer, &n, nullptr);
    std::vector<VkExtensionProperties> v(n);
    vkEnumerateInstanceExtensionProperties(layer, &n, v.data());
    for (auto& e : v)
        if (!std::strcmp(e.extensionName, name))
            return true;
    return false;
}

bool has_cstr_ext(const std::vector<const char*>& exts, const char* name) {
    for (const char* e : exts)
        if (e && std::strcmp(e, name) == 0)
            return true;
    return false;
}

// Images over game memory, indexed spatially by [guest_va, guest_va + guest_bytes): the GPU memory component's change
// listener marks the ones whose bytes changed stale, so they are refreshed from the game's tiled bytes before use.
// Multisampled images over game memory are also tracked separately so CPU-write checks (q24) stay O(|MSAA|).

} // namespace

bool VkDeviceContext::create_instance_and_device() {
    // Auto is resolved from the display variables by apply_standalone_env; a host config without it gets a window.
    const WindowMode mode = config_.window_mode == WindowMode::Auto ? WindowMode::Visible : config_.window_mode;
    std::vector<const char*> inst_exts;
    uint32_t initial_dm_w = 0, initial_dm_h = 0;
    if (mode == WindowMode::Visible || mode == WindowMode::Hidden) {
        // Publish a Freedesktop-standard reverse-DNS Wayland app_id / X11 class so compositors (e.g. Hyprland
        // VRR/tearing rules) can match the window cleanly without overriding user-provided SDL_APP_ID.
        SDL_SetHintWithPriority(SDL_HINT_APP_ID, "com.example.title", SDL_HINT_DEFAULT);
        // A named screen goes first in SDL's list, so the primary display, where the new window goes full screen.
        if (!config_.output_name.empty())
            SDL_SetHint(SDL_HINT_VIDEO_DISPLAY_PRIORITY, config_.output_name.c_str());
        // X11/XWayland surfaces commonly lack HDR10. Prefer Wayland only for explicit HDR On; Auto and Off
        // leave the choice to SDL. A user's SDL_VIDEO_DRIVER takes precedence over this default hint.
        if (prefer_wayland_for_hdr(config_.display.hdr_mode))
            SDL_SetHintWithPriority(SDL_HINT_VIDEO_DRIVER, "wayland,x11", SDL_HINT_DEFAULT);
        if (SDL_InitSubSystem(SDL_INIT_VIDEO)) {
            window_state_.sdl_initialized = true;
            // SDL's driver query is main-thread-only; swapchain recreation can run on the present worker.
            const char* driver = SDL_GetCurrentVideoDriver();
            window_state_.video_driver = driver ? driver : "none";
            // Create the toplevel as a normal resizable Vulkan window first and request fullscreen via
            // SDL_SetWindowFullscreen immediately after: on wlroots/Hyprland, creating directly with
            // SDL_WINDOW_FULLSCREEN races initial xdg_toplevel mapping and often stalls on a pre-map tiled configure.
            const SDL_WindowFlags f =
                SDL_WINDOW_VULKAN |
                (mode == WindowMode::Hidden ? SDL_WINDOW_HIDDEN
                                            : (SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY));
            window_state_.window =
                SDL_CreateWindow(config_.window_title.c_str(), int(config_.width), int(config_.height), f);
            if (window_state_.window) {
                if (mode == WindowMode::Visible) {
                    SDL_DisableScreenSaver();
                    if (config_.display.fullscreen)
                        SDL_SetWindowFullscreen(window_state_.window, true);
                    // On Wayland, SDL_WINDOW_FULLSCREEN and initial tiled configures arrive asynchronously.
                    // Sync the window before querying pixel dimensions so swapchain creation and
                    // native_display_mode latch the real fullscreen/tiled extent rather than a transient
                    // pre-fullscreen size (which otherwise locks the game to a mismatched aspect ratio).
                    SDL_SyncWindow(window_state_.window);
                }
                if (!config_.window_icon_path.empty()) {
                    if (SDL_Surface* icon = SDL_LoadPNG(config_.window_icon_path.c_str())) {
                        SDL_SetWindowIcon(window_state_.window, icon);
                        SDL_DestroySurface(icon);
                    }
                }
                int pw = 0, ph = 0;
                if (!SDL_GetWindowSizeInPixels(window_state_.window, &pw, &ph)) {
                    pw = 0;
                    ph = 0;
                }
                uint64_t fs_wait_ns = 0;
                bool fs_pending = false;
                if (mode == WindowMode::Visible && config_.display.fullscreen) {
                    if (const SDL_DisplayID did = SDL_GetDisplayForWindow(window_state_.window)) {
                        if (const SDL_DisplayMode* dm = SDL_GetCurrentDisplayMode(did); dm && dm->w > 0 && dm->h > 0) {
                            const float density = dm->pixel_density > 0.0f ? dm->pixel_density : 1.0f;
                            initial_dm_w = uint32_t(std::lround(double(dm->w) * double(density)));
                            initial_dm_h = uint32_t(std::lround(double(dm->h) * double(density)));
                        }
                    }
                    // On Wayland (e.g. Hyprland), SDL_SyncWindow may return on an intermediate tiled configure before
                    // the compositor delivers the fullscreen xdg_toplevel.configure. Pump/wait briefly (bounded to 300
                    // ms) so we latch the real fullscreen pixel extent when configure is pending.
                    constexpr uint64_t kFullscreenWaitBudgetNs = 300'000'000ull;
                    const uint64_t wait_start_ns = SDL_GetTicksNS();
                    const uint64_t deadline_ns = wait_start_ns + kFullscreenWaitBudgetNs;
                    while (fullscreen_configure_pending(
                        (SDL_GetWindowFlags(window_state_.window) & SDL_WINDOW_FULLSCREEN) != 0, pw, ph, initial_dm_w,
                        initial_dm_h, config_.width, config_.height)) {
                        const uint64_t now_ns = SDL_GetTicksNS();
                        if (now_ns >= deadline_ns)
                            break;
                        SDL_PumpEvents();
                        SDL_SyncWindow(window_state_.window);
                        if (!SDL_GetWindowSizeInPixels(window_state_.window, &pw, &ph)) {
                            pw = 0;
                            ph = 0;
                        }
                        if (!fullscreen_configure_pending(
                                (SDL_GetWindowFlags(window_state_.window) & SDL_WINDOW_FULLSCREEN) != 0, pw, ph,
                                initial_dm_w, initial_dm_h, config_.width, config_.height))
                            break;
                        SDL_Delay(10);
                    }
                    fs_wait_ns = SDL_GetTicksNS() - wait_start_ns;
                    fs_pending = fullscreen_configure_pending(
                        (SDL_GetWindowFlags(window_state_.window) & SDL_WINDOW_FULLSCREEN) != 0, pw, ph, initial_dm_w,
                        initial_dm_h, config_.width, config_.height);
                }
                const VkExtent2D init_px =
                    resolve_initial_window_pixel_extent(mode == WindowMode::Visible, config_.display.fullscreen, pw, ph,
                                                        initial_dm_w, initial_dm_h, config_.width, config_.height);
                if (init_px.width > 0 && init_px.height > 0) {
                    window_pixel_w_.store(init_px.width, std::memory_order_release);
                    window_pixel_h_.store(init_px.height, std::memory_order_release);
                }
                log_window_created(mode == WindowMode::Visible, pw, ph, init_px, fs_wait_ns, fs_pending);
                refresh_window_hdr_state();
                uint32_t n = 0;
                const char* const* e = SDL_Vulkan_GetInstanceExtensions(&n);
                inst_exts.assign(e, e + n);
                PresentTiming::add_instance_extensions(inst_exts);
                present_->surface_maint_ext = SwapchainMaintenance::add_instance_extensions(inst_exts);
                if (has_instance_extension(VK_EXT_SWAPCHAIN_COLOR_SPACE_EXTENSION_NAME)) {
                    if (!has_cstr_ext(inst_exts, VK_EXT_SWAPCHAIN_COLOR_SPACE_EXTENSION_NAME))
                        inst_exts.push_back(VK_EXT_SWAPCHAIN_COLOR_SPACE_EXTENSION_NAME);
                    present_->swapchain_colorspace_ext = true;
                }
            }
        }
        if (!window_state_.window)
            DIAG(gpu_init_failed, "type=window fallback=offscreen");
    }
    mark("SDL window");
    std::vector<const char*> layers;
    const FaultHistoryConfig& fault = config_.fault;
    detailed_fault_tracing_.store(fault.detailed(), std::memory_order_release);
    fault_history_.configure(fault);
    const bool fault_diag = fault.checkpoints || fault.history;
    bool debug_utils_inst = false;
    validation_enabled_ = false;
    sync_validation_enabled_ = false;
    bool use_syncval_features = false;
    bool use_syncval_layer_settings = false;
    const bool want_validation = config_.enable_validation || config_.enable_sync_validation;
    if (want_validation && has_layer("VK_LAYER_KHRONOS_validation")) {
        layers.push_back("VK_LAYER_KHRONOS_validation");
        if (!has_cstr_ext(inst_exts, VK_EXT_DEBUG_UTILS_EXTENSION_NAME))
            inst_exts.push_back(VK_EXT_DEBUG_UTILS_EXTENSION_NAME);
        debug_utils_inst = true;
        validation_enabled_ = true;
        if (config_.enable_sync_validation) {
            const bool has_val_features =
                has_instance_extension(VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME) ||
                has_layer_instance_extension("VK_LAYER_KHRONOS_validation", VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME);
            const bool has_layer_settings =
                has_instance_extension(VK_EXT_LAYER_SETTINGS_EXTENSION_NAME) ||
                has_layer_instance_extension("VK_LAYER_KHRONOS_validation", VK_EXT_LAYER_SETTINGS_EXTENSION_NAME);
            if (has_val_features) {
                if (!has_cstr_ext(inst_exts, VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME))
                    inst_exts.push_back(VK_EXT_VALIDATION_FEATURES_EXTENSION_NAME);
                use_syncval_features = true;
            }
            if (has_layer_settings) {
                if (!has_cstr_ext(inst_exts, VK_EXT_LAYER_SETTINGS_EXTENSION_NAME))
                    inst_exts.push_back(VK_EXT_LAYER_SETTINGS_EXTENSION_NAME);
                use_syncval_layer_settings = true;
            }
            sync_validation_enabled_ = use_syncval_features || use_syncval_layer_settings;
            if (!sync_validation_enabled_)
                DIAG(gpu_degraded, "type=missing_vk_syncval");
        }
    } else if (config_.enable_sync_validation) {
        DIAG(gpu_degraded, "type=missing_vk_syncval");
    }
    if (fault_diag && !debug_utils_inst) {
        uint32_t ie_n = 0;
        vkEnumerateInstanceExtensionProperties(nullptr, &ie_n, nullptr);
        std::vector<VkExtensionProperties> ie(ie_n);
        vkEnumerateInstanceExtensionProperties(nullptr, &ie_n, ie.data());
        for (const auto& e : ie)
            if (std::strcmp(e.extensionName, VK_EXT_DEBUG_UTILS_EXTENSION_NAME) == 0) {
                inst_exts.push_back(VK_EXT_DEBUG_UTILS_EXTENSION_NAME);
                debug_utils_inst = true;
                break;
            }
    }
    // Opt-in debug labels (GFX_DEBUG_LABELS) and hardware counters (GFX_NVPERF): nothing when off.
    if (config_.diag.debug_labels && !debug_utils_inst && has_instance_extension(VK_EXT_DEBUG_UTILS_EXTENSION_NAME)) {
        inst_exts.push_back(VK_EXT_DEBUG_UTILS_EXTENSION_NAME);
        debug_utils_inst = true;
    }
    {
        NvPerfRequest nv = config_.nvperf;
        if (nv.dir.empty())
            nv.dir = nvperf_default_dir();
        nvperf_.configure(nv);
    }
    nvperf_.add_instance_extensions(VK_API_VERSION_1_4, inst_exts);
    // Opt-in NGX DLSS instance extensions: zero calls and zero extra extensions when SR, FG, and NR are all Off.
    std::vector<std::string> ngx_inst_exts_storage;
    if (config_.dlss_sr_mode != DlssSrMode::Off || config_.dlss_fg_mode != DlssFgMode::Off || config_.dlss_nr) {
        const bool include_fg = (config_.dlss_fg_mode != DlssFgMode::Off);
        const bool include_rr = config_.dlss_rr && (config_.dlss_sr_mode != DlssSrMode::Off);
        const bool include_nr = config_.dlss_nr;
        if (NgxDlss::available() || include_nr) {
            std::string ngx_diag;
            if (NgxDlss::query_instance_extensions(resolve_dlss_feature_dir(), ngx_inst_exts_storage,
                                                   resolve_dlss_data_dir(), include_fg, &ngx_diag, include_rr,
                                                   include_nr)) {
                for (const auto& ext : ngx_inst_exts_storage) {
                    if (has_instance_extension(ext.c_str()) && !has_cstr_ext(inst_exts, ext.c_str()))
                        inst_exts.push_back(ext.c_str());
                }
            } else {
                char quoted[768];
                DIAG(gpu_dlss_failed, "type=instance_extensions text=%s",
                     diag::quote(quoted, sizeof quoted, ngx_diag.c_str()));
            }
        } else {
            DIAG(gpu_dlss_failed, "type=missing_sdk sr=%s fg=%s", dlss_sr_mode_name(config_.dlss_sr_mode),
                 dlss_fg_mode_name(config_.dlss_fg_mode));
        }
    }
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "vkx-host";
    app.apiVersion = VK_API_VERSION_1_4;
    VkDebugUtilsMessengerCreateInfoEXT dci{VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT};
    dci.messageSeverity = VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT;
    dci.messageType = VK_DEBUG_UTILS_MESSAGE_TYPE_GENERAL_BIT_EXT | VK_DEBUG_UTILS_MESSAGE_TYPE_VALIDATION_BIT_EXT;
    dci.pfnUserCallback = &VkDeviceContext::on_validation;
    dci.pUserData = this;
    const VkValidationFeatureEnableEXT syncval_feature = VK_VALIDATION_FEATURE_ENABLE_SYNCHRONIZATION_VALIDATION_EXT;
    VkValidationFeaturesEXT syncval_features{VK_STRUCTURE_TYPE_VALIDATION_FEATURES_EXT};
    syncval_features.enabledValidationFeatureCount = 1;
    syncval_features.pEnabledValidationFeatures = &syncval_feature;
    const VkBool32 syncval_true = VK_TRUE;
    std::vector<VkLayerSettingEXT> syncval_settings;
    VkLayerSettingsCreateInfoEXT layer_settings_ci{VK_STRUCTURE_TYPE_LAYER_SETTINGS_CREATE_INFO_EXT};
    if (use_syncval_layer_settings) {
        if (!use_syncval_features) {
            syncval_settings.push_back(
                {"VK_LAYER_KHRONOS_validation", "validate_sync", VK_LAYER_SETTING_TYPE_BOOL32_EXT, 1, &syncval_true});
        }
        syncval_settings.push_back({"VK_LAYER_KHRONOS_validation", "syncval_submit_time_validation",
                                    VK_LAYER_SETTING_TYPE_BOOL32_EXT, 1, &syncval_true});
        layer_settings_ci.settingCount = uint32_t(syncval_settings.size());
        layer_settings_ci.pSettings = syncval_settings.data();
    }
    const void* inst_pnext = nullptr;
    if (validation_enabled_) {
        dci.pNext = inst_pnext;
        inst_pnext = &dci;
    }
    if (use_syncval_features) {
        syncval_features.pNext = inst_pnext;
        inst_pnext = &syncval_features;
    }
    if (use_syncval_layer_settings) {
        layer_settings_ci.pNext = inst_pnext;
        inst_pnext = &layer_settings_ci;
    }
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pNext = inst_pnext;
    ici.pApplicationInfo = &app;
    ici.enabledLayerCount = uint32_t(layers.size());
    ici.ppEnabledLayerNames = layers.data();
    ici.enabledExtensionCount = uint32_t(inst_exts.size());
    ici.ppEnabledExtensionNames = inst_exts.data();
    if (const VkResult result = vkCreateInstance(&ici, nullptr, &instance_); result != VK_SUCCESS) {
        DIAG(gpu_vk_error, "operation=vkCreateInstance code=%d", int(result));
        return false;
    }
    if (validation_enabled_) {
        auto mk = reinterpret_cast<PFN_vkCreateDebugUtilsMessengerEXT>(
            vkGetInstanceProcAddr(instance_, "vkCreateDebugUtilsMessengerEXT"));
        if (mk) {
            dci.pNext = nullptr;
            mk(instance_, &dci, nullptr, &messenger_);
        }
    }
    if (fault_diag && debug_utils_inst) {
        auto mk = reinterpret_cast<PFN_vkCreateDebugUtilsMessengerEXT>(
            vkGetInstanceProcAddr(instance_, "vkCreateDebugUtilsMessengerEXT"));
        if (mk) {
            VkDebugUtilsMessengerCreateInfoEXT abci{VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT};
            abci.messageSeverity = VK_DEBUG_UTILS_MESSAGE_SEVERITY_INFO_BIT_EXT;
            abci.messageType = VK_DEBUG_UTILS_MESSAGE_TYPE_DEVICE_ADDRESS_BINDING_BIT_EXT;
            abci.pfnUserCallback = &VkDeviceContext::on_address_binding;
            abci.pUserData = this;
            mk(instance_, &abci, nullptr, &addr_messenger_);
        }
    }
    debug_labels_.load(instance_, debug_utils_inst, config_.diag.debug_labels);
    mark("vkCreateInstance");
    if (window_state_.window && !SDL_Vulkan_CreateSurface(window_state_.window, instance_, nullptr, &surface_)) {
        char quoted[768];
        DIAG(gpu_init_failed, "type=surface fallback=offscreen text=%s",
             diag::quote(quoted, sizeof quoted, SDL_GetError()));
        surface_ = VK_NULL_HANDLE;
    }

    // The discrete GPU (this machine: RTX 5080) and a family with graphics, compute and sparse binding: one queue of
    // it carries the game's work and the GPU memory component's binds and uploads, all made by one submission thread
    // (README: what orders what).
    uint32_t n = 0;
    vkEnumeratePhysicalDevices(instance_, &n, nullptr);
    std::vector<VkPhysicalDevice> pds(n);
    vkEnumeratePhysicalDevices(instance_, &n, pds.data());
    // GFX_VK_DEVICE=<part of a device name> picks another device (tests run on llvmpipe first); otherwise the discrete
    // GPU (RADV's graphics family has the one queue that needs).
    const std::string& pick = config_.device.name;
    for (VkPhysicalDevice pd : pds) {
        VkPhysicalDeviceProperties p{};
        vkGetPhysicalDeviceProperties(pd, &p);
        if (!pick.empty() ? !std::strstr(p.deviceName, pick.c_str())
                          : p.deviceType != VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU)
            continue;
        uint32_t nf = 0;
        vkGetPhysicalDeviceQueueFamilyProperties(pd, &nf, nullptr);
        std::vector<VkQueueFamilyProperties> qf(nf);
        vkGetPhysicalDeviceQueueFamilyProperties(pd, &nf, qf.data());
        for (uint32_t i = 0; i < nf; ++i) {
            const VkQueueFlags want = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
            if ((qf[i].queueFlags & want) != want)
                continue;
            if (surface_) {
                VkBool32 sup = VK_FALSE;
                vkGetPhysicalDeviceSurfaceSupportKHR(pd, i, surface_, &sup);
                if (!sup)
                    continue;
            }
            phys_ = pd;
            phys_props_ = p;
            family_ = i;
            timestamp_valid_bits_ = qf[i].timestampValidBits;
            // Async compute lanes run on a compute-only queue family when the device offers one (one universal queue
            // plus compute-family queues), falling back to extra queues of the universal family and clamped to what
            // the families offer. When no compute-only family exists and the universal family has >= 2 queues (e.g.
            // llvmpipe), reserve 1 queue for the dedicated `present_vk_queue_` owned by `gfx_present`.
            family_queue_count_ = qf[i].queueCount;
            compute_family_ = UINT32_MAX;
            for (uint32_t j = 0; j < nf; ++j) {
                if ((qf[j].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) != VK_QUEUE_COMPUTE_BIT ||
                    !qf[j].timestampValidBits || qf[j].timestampValidBits != qf[i].timestampValidBits)
                    continue;
                compute_family_ = j;
                break;
            }
            const uint32_t max_universal_queues = (compute_family_ == UINT32_MAX && qf[i].queueCount >= 2u)
                                                      ? std::min<uint32_t>(qf[i].queueCount - 1u, kMaxQueues)
                                                      : std::min<uint32_t>(qf[i].queueCount, kMaxQueues);
            const uint32_t max_queues = (compute_family_ != UINT32_MAX)
                                            ? (1u + std::min(kMaxQueues - 1u, qf[compute_family_].queueCount))
                                            : max_universal_queues;
            vk_queue_count_ =
                std::clamp<uint32_t>(requested_vk_queue_count(config_.device, config_.nvperf), 1u, max_queues);
            if (vk_queue_count_ == 1)
                compute_family_ = UINT32_MAX;
            transfer_family_ = UINT32_MAX;
            if (config_.device.transfer_queue_family) {
                for (uint32_t j = 0; j < nf; ++j) {
                    const VkQueueFlags mask = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT;
                    if ((qf[j].queueFlags & mask) != VK_QUEUE_TRANSFER_BIT)
                        continue;
                    if (!qf[j].timestampValidBits || qf[j].timestampValidBits != qf[i].timestampValidBits)
                        continue;
                    transfer_family_ = j;
                    break;
                }
            }
            gpu_name_ = p.deviceName;
            memory::heavy_lock_set_device(p.vendorID); // the compile lock's estimates are per driver
            if (p.limits.timestampPeriod > 0)
                timestamp_hz_ = uint64_t(1e9 / double(p.limits.timestampPeriod));
            break;
        }
        if (phys_)
            break;
    }
    if (!phys_) {
        DIAG(gpu_init_failed, "type=no_compatible_queue");
        return false;
    }
    // DLSS (SR, FG, RR, NR) runs on NVIDIA's cards only: on any other card the settings go off here, before NGX's
    // device extensions are asked for and before init_ngx_dlss.
    if (phys_props_.vendorID != 0x10de && (config_.dlss_sr_mode != DlssSrMode::Off ||
                                           config_.dlss_fg_mode != DlssFgMode::Off || config_.dlss_nr)) {
        DIAG(gpu_degraded, "type=dlss_needs_nvidia gpu=%s", gpu_name_.c_str());
        config_.dlss_sr_mode = DlssSrMode::Off;
        config_.dlss_fg_mode = DlssFgMode::Off;
        config_.dlss_rr = false;
        config_.dlss_nr = false;
    }
    // Latch the real Vulkan surface target extent now (after SDL sync + surface creation, before init_ngx_dlss()
    // and create_swapchain()) so DLSS SR/FG, swapchain creation, and native_display_mode share one source of truth.
    if (surface_) {
        if (window_state_.window) {
            int pw = 0, ph = 0;
            if (!SDL_GetWindowSizeInPixels(window_state_.window, &pw, &ph)) {
                pw = 0;
                ph = 0;
            }
            const VkExtent2D cur_px =
                resolve_initial_window_pixel_extent(mode == WindowMode::Visible, config_.display.fullscreen, pw, ph,
                                                    initial_dm_w, initial_dm_h, config_.width, config_.height);
            if (cur_px.width > 0 && cur_px.height > 0) {
                window_pixel_w_.store(cur_px.width, std::memory_order_release);
                window_pixel_h_.store(cur_px.height, std::memory_order_release);
            }
        }
        VkSurfaceCapabilitiesKHR caps{};
        vkGetPhysicalDeviceSurfaceCapabilitiesKHR(phys_, surface_, &caps);
        present_->target_extent = resolve_surface_target_extent(caps, window_pixel_w_.load(std::memory_order_acquire),
                                                                window_pixel_h_.load(std::memory_order_acquire),
                                                                config_.width, config_.height);
        if (present_->target_extent.width > 0 && present_->target_extent.height > 0) {
            window_pixel_w_.store(present_->target_extent.width, std::memory_order_release);
            window_pixel_h_.store(present_->target_extent.height, std::memory_order_release);
        } else {
            present_->target_extent = {config_.width, config_.height};
        }
    } else {
        present_->target_extent = {config_.width, config_.height};
    }
    // Every game image lives in GENERAL, which is valid everywhere the layer uses it; VK_KHR_unified_image_layouts
    // adds that it costs nothing. RADV on this machine's Radeon lacks it: there GENERAL is used all the same.
    const bool unified_layouts = has_device_extension(phys_, VK_KHR_UNIFIED_IMAGE_LAYOUTS_EXTENSION_NAME);
    if (!unified_layouts)
        DIAG(gpu_degraded, "type=missing_unified_image_layouts gpu=%s", gpu_name_.c_str());
    vkGetPhysicalDeviceMemoryProperties(phys_, &mem_props_);
    mark("surface, physical device");

    std::vector<const char*> dev_exts;
    if (unified_layouts)
        dev_exts.push_back(VK_KHR_UNIFIED_IMAGE_LAYOUTS_EXTENSION_NAME);
    if (surface_)
        dev_exts.push_back(VK_KHR_SWAPCHAIN_EXTENSION_NAME);
    VkPhysicalDeviceUnifiedImageLayoutsFeaturesKHR ul{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_UNIFIED_IMAGE_LAYOUTS_FEATURES_KHR};
    ul.unifiedImageLayouts = VK_TRUE;
    // The bindless store (descriptor_heap.h): VK_EXT_descriptor_heap, and null descriptors for index 0.
    // RADV has it from Mesa 26.1; vkx asks for Mesa 26.2 (the memory calls it makes were checked there).
    if (!has_device_extension(phys_, VK_EXT_DESCRIPTOR_HEAP_EXTENSION_NAME)) {
        DIAG(gpu_init_failed, "type=missing_extension ext=VK_EXT_descriptor_heap gpu=%s hint=%s", gpu_name_.c_str(),
             phys_props_.vendorID == 0x1002 ? "Mesa_26.2_or_newer" : "update_the_graphics_driver");
        return false;
    }
    dev_exts.push_back(VK_EXT_DESCRIPTOR_HEAP_EXTENSION_NAME);
    dev_exts.push_back(VK_KHR_ROBUSTNESS_2_EXTENSION_NAME);
    // Compute programs whose lanes talk are translated convergent (translator design, section 3): quad derivatives
    // and subgroup-uniform control flow.
    // Console samplers with their own border colour (slot 61): registered in the descriptor heap, colour without a
    // format (descriptor_heap.h add_sampler).
    dev_exts.push_back(VK_EXT_CUSTOM_BORDER_COLOR_EXTENSION_NAME);
    VkPhysicalDeviceCustomBorderColorFeaturesEXT cbc{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT};
    cbc.customBorderColors = VK_TRUE;
    cbc.customBorderColorWithoutFormat = VK_TRUE;
    dev_exts.push_back(VK_KHR_COMPUTE_SHADER_DERIVATIVES_EXTENSION_NAME);
    // Subgroup-uniform control flow is a property the device reports, required only by pipelines whose translation
    // asks for it (ProgramTranslation::needs_uniform_control_flow): llvmpipe lacks it, and the layer comes up there.
    {
        uint32_t ne = 0;
        vkEnumerateDeviceExtensionProperties(phys_, nullptr, &ne, nullptr);
        std::vector<VkExtensionProperties> exts(ne);
        vkEnumerateDeviceExtensionProperties(phys_, nullptr, &ne, exts.data());
        for (const auto& e : exts)
            if (!std::strcmp(e.extensionName, VK_KHR_SHADER_SUBGROUP_UNIFORM_CONTROL_FLOW_EXTENSION_NAME))
                caps_.uniform_control_flow = true;
            else if (!std::strcmp(e.extensionName, VK_EXT_MESH_SHADER_EXTENSION_NAME))
                caps_.mesh_shader = true;
    }
    {
        VkFormatProperties fp{};
        vkGetPhysicalDeviceFormatProperties(phys_, VK_FORMAT_D16_UNORM_S8_UINT, &fp);
        caps_.d16s8 = (fp.optimalTilingFeatures & VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT) != 0;
        const bool has_rb2_ext = has_device_extension(phys_, VK_KHR_ROBUSTNESS_2_EXTENSION_NAME) ||
                                 has_device_extension(phys_, VK_EXT_ROBUSTNESS_2_EXTENSION_NAME);
        VkPhysicalDeviceRobustness2PropertiesKHR rb2p{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_PROPERTIES_KHR};
        VkPhysicalDeviceVulkan13Properties p13{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_PROPERTIES,
                                               has_rb2_ext ? &rb2p : nullptr};
        VkPhysicalDeviceVulkan12Properties p12{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_PROPERTIES, &p13};
        VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &p12};
        vkGetPhysicalDeviceProperties2(phys_, &p2);
        caps_.quad_divergent_implicit_lod = p12.quadDivergentImplicitLod == VK_TRUE;
        caps_.float16_szinp = p12.shaderSignedZeroInfNanPreserveFloat16 == VK_TRUE;
        native_buffer_caps_.robust_storage_buffer_alignment =
            has_rb2_ext ? uint32_t(rb2p.robustStorageBufferAccessSizeAlignment) : 0u;
        native_buffer_caps_.robust_uniform_buffer_alignment =
            has_rb2_ext ? uint32_t(rb2p.robustUniformBufferAccessSizeAlignment) : 0u;
        native_buffer_caps_.min_storage_buffer_offset_alignment =
            uint32_t(p2.properties.limits.minStorageBufferOffsetAlignment);
        native_buffer_caps_.min_texel_buffer_offset_alignment =
            uint32_t(p2.properties.limits.minTexelBufferOffsetAlignment);
        native_buffer_caps_.uniform_texel_offset_alignment = uint32_t(p13.uniformTexelBufferOffsetAlignmentBytes);
        native_buffer_caps_.storage_texel_offset_alignment = uint32_t(p13.storageTexelBufferOffsetAlignmentBytes);
        native_buffer_caps_.uniform_texel_single_texel_alignment =
            p13.uniformTexelBufferOffsetSingleTexelAlignment == VK_TRUE;
        native_buffer_caps_.storage_texel_single_texel_alignment =
            p13.storageTexelBufferOffsetSingleTexelAlignment == VK_TRUE;
        native_buffer_caps_.max_texel_buffer_elements = p2.properties.limits.maxTexelBufferElements;
        native_buffer_caps_.max_storage_buffer_range = p2.properties.limits.maxStorageBufferRange;
    }
    if (caps_.uniform_control_flow)
        dev_exts.push_back(VK_KHR_SHADER_SUBGROUP_UNIFORM_CONTROL_FLOW_EXTENSION_NAME);
    // The game's 9,282 mesh programs (q66) run as Vulkan mesh shaders. Only the mesh stage: the game ships no
    // amplification program, so no task stage is enabled. A device without the extension still comes up, and refuses
    // mesh pipelines by name.
    VkPhysicalDeviceMeshShaderFeaturesEXT msf{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT};
    if (caps_.mesh_shader) {
        dev_exts.push_back(VK_EXT_MESH_SHADER_EXTENSION_NAME);
        msf.meshShader = VK_TRUE;
        VkPhysicalDeviceMeshShaderPropertiesEXT mp{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_PROPERTIES_EXT};
        VkPhysicalDeviceVulkan13Properties p13{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_PROPERTIES, &mp};
        VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &p13};
        vkGetPhysicalDeviceProperties2(phys_, &p2);
        caps_.mesh_limits = {mp.maxMeshWorkGroupInvocations,
                             mp.maxPreferredMeshWorkGroupInvocations,
                             mp.maxMeshOutputVertices,
                             mp.maxMeshOutputPrimitives,
                             mp.maxMeshSharedMemorySize,
                             p13.minSubgroupSize,
                             p13.maxSubgroupSize,
                             (p13.requiredSubgroupSizeStages & VK_SHADER_STAGE_MESH_BIT_EXT) != 0};
    }
    // Translated image loads and stores declare their storage images without a format (the console's resource words
    // carry it), so the device must read and write such images; one that cannot is refused here, by name.
    // 64-bit image atomics (685 of the game's programs use a 64-bit image_atomic_umax): enabled where the device has
    // them; elsewhere the device still comes up and a translation that needs them is refused at pipeline creation.
    VkPhysicalDeviceShaderImageAtomicInt64FeaturesEXT ia64{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_IMAGE_ATOMIC_INT64_FEATURES_EXT};
    {
        const bool has_ext = has_device_extension(phys_, VK_EXT_SHADER_IMAGE_ATOMIC_INT64_EXTENSION_NAME);
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, has_ext ? &ia64 : nullptr};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        for (auto [ok, name] :
             {std::pair{have.features.shaderStorageImageReadWithoutFormat, "shaderStorageImageReadWithoutFormat"},
              std::pair{have.features.shaderStorageImageWriteWithoutFormat, "shaderStorageImageWriteWithoutFormat"}})
            if (!ok) {
                DIAG(gpu_init_failed, "type=missing_feature feature=%s", name);
                return false;
            }
        caps_.image_int64_atomics = has_ext && ia64.shaderImageInt64Atomics;
        ia64 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_IMAGE_ATOMIC_INT64_FEATURES_EXT};
        ia64.shaderImageInt64Atomics = VK_TRUE;
        if (caps_.image_int64_atomics)
            dev_exts.push_back(VK_EXT_SHADER_IMAGE_ATOMIC_INT64_EXTENSION_NAME);
    }
    // What translations state they need beyond the base (xlat::Description: interpolation with per-vertex values and
    // a fused multiply-add, 64-bit float arithmetic): enabled where the device has it; elsewhere such a translation is
    // refused by name (enables()).
    VkPhysicalDeviceFragmentShaderBarycentricFeaturesKHR bary{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADER_BARYCENTRIC_FEATURES_KHR};
    VkPhysicalDeviceShaderFmaFeaturesKHR fma{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_FMA_FEATURES_KHR};
    // Quad operations with the console's quad semantics (a quad's lanes stay together): quad control, which needs
    // maximal reconvergence.
    VkPhysicalDeviceShaderMaximalReconvergenceFeaturesKHR mrc{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_MAXIMAL_RECONVERGENCE_FEATURES_KHR};
    VkPhysicalDeviceShaderQuadControlFeaturesKHR quad{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_QUAD_CONTROL_FEATURES_KHR};
    // The rasteriser-ordered section of the ten PS_PedTexturedCutOutTint_Zero programs: pixel interlock, ordered.
    VkPhysicalDeviceFragmentShaderInterlockFeaturesEXT fsi{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADER_INTERLOCK_FEATURES_EXT};
    bool float64 = false, int16 = false, float16 = false, int8 = false, storage8 = false, storage16 = false;
    bool frag_stores = false, vert_stores = false, min_lod = false;
    bool robust_buf = false, ssbo_nonuniform = false, utexel_dyn = false, utexel_nonuniform = false;
    bool stexel_dyn = false, stexel_nonuniform = false;
    bool has_vmm = false;
    bool csd_quads = true, csd_linear = true;
    caps_.compute_shader_derivatives_ok = false;
    {
        const bool has_bary = has_device_extension(phys_, VK_KHR_FRAGMENT_SHADER_BARYCENTRIC_EXTENSION_NAME);
        const bool has_fma = has_device_extension(phys_, VK_KHR_SHADER_FMA_EXTENSION_NAME);
        const bool has_quad = has_device_extension(phys_, VK_KHR_SHADER_QUAD_CONTROL_EXTENSION_NAME) &&
                              has_device_extension(phys_, VK_KHR_SHADER_MAXIMAL_RECONVERGENCE_EXTENSION_NAME);
        const bool has_csd = has_device_extension(phys_, VK_KHR_COMPUTE_SHADER_DERIVATIVES_EXTENSION_NAME);
        VkPhysicalDeviceComputeShaderDerivativesFeaturesKHR have_csd{
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COMPUTE_SHADER_DERIVATIVES_FEATURES_KHR};
        bary.pNext = has_csd ? static_cast<void*>(&have_csd) : nullptr;
        mrc.pNext = has_bary ? static_cast<void*>(&bary) : bary.pNext;
        quad.pNext = &mrc;
        fma.pNext = has_quad ? static_cast<void*>(&quad) : mrc.pNext;
        const bool has_fsi = has_device_extension(phys_, VK_EXT_FRAGMENT_SHADER_INTERLOCK_EXTENSION_NAME);
        fsi.pNext = has_fma ? static_cast<void*>(&fma) : fma.pNext;
        VkPhysicalDeviceVulkan12Features have12{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
                                                has_fsi ? static_cast<void*>(&fsi) : fsi.pNext};
        VkPhysicalDeviceVulkan11Features have11{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, &have12};
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &have11};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        const bool use_fsi = has_fsi && fsi.fragmentShaderPixelInterlock;
        fsi = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADER_INTERLOCK_FEATURES_EXT};
        fsi.fragmentShaderPixelInterlock = use_fsi;
        if (use_fsi)
            dev_exts.push_back(VK_EXT_FRAGMENT_SHADER_INTERLOCK_EXTENSION_NAME);
        float64 = have.features.shaderFloat64;
        int16 = have.features.shaderInt16;
        float16 = have12.shaderFloat16;
        int8 = have12.shaderInt8;
        storage8 = have12.storageBuffer8BitAccess;
        storage16 = have11.storageBuffer16BitAccess;
        caps_.storage_io16 = have11.storageInputOutput16 == VK_TRUE;
        frag_stores = have.features.fragmentStoresAndAtomics;
        vert_stores = have.features.vertexPipelineStoresAndAtomics;
        min_lod = have.features.shaderResourceMinLod;
        robust_buf = have.features.robustBufferAccess == VK_TRUE;
        ssbo_nonuniform = have12.shaderStorageBufferArrayNonUniformIndexing == VK_TRUE;
        utexel_dyn = have12.shaderUniformTexelBufferArrayDynamicIndexing == VK_TRUE;
        utexel_nonuniform = have12.shaderUniformTexelBufferArrayNonUniformIndexing == VK_TRUE;
        stexel_dyn = have12.shaderStorageTexelBufferArrayDynamicIndexing == VK_TRUE;
        stexel_nonuniform = have12.shaderStorageTexelBufferArrayNonUniformIndexing == VK_TRUE;
        caps_.shader_output_layer = have12.shaderOutputLayer == VK_TRUE;
        has_vmm = have12.vulkanMemoryModel == VK_TRUE && have12.vulkanMemoryModelDeviceScope == VK_TRUE;
        const bool use_bary = has_bary && bary.fragmentShaderBarycentric;
        const bool use_fma = has_fma && fma.shaderFmaFloat32 && (!float16 || fma.shaderFmaFloat16);
        const bool use_quad = has_quad && quad.shaderQuadControl && mrc.shaderMaximalReconvergence;
        csd_quads = has_csd && have_csd.computeDerivativeGroupQuads == VK_TRUE;
        csd_linear = has_csd && have_csd.computeDerivativeGroupLinear == VK_TRUE;
        caps_.compute_shader_derivatives_ok = csd_linear && use_quad;
        bary = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADER_BARYCENTRIC_FEATURES_KHR};
        bary.fragmentShaderBarycentric = use_bary;
        fma = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_FMA_FEATURES_KHR};
        fma.shaderFmaFloat32 = use_fma;
        fma.shaderFmaFloat16 = use_fma && float16;
        if (use_bary)
            dev_exts.push_back(VK_KHR_FRAGMENT_SHADER_BARYCENTRIC_EXTENSION_NAME);
        if (use_fma)
            dev_exts.push_back(VK_KHR_SHADER_FMA_EXTENSION_NAME);
        mrc = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_MAXIMAL_RECONVERGENCE_FEATURES_KHR};
        mrc.shaderMaximalReconvergence = use_quad;
        quad = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_QUAD_CONTROL_FEATURES_KHR};
        quad.shaderQuadControl = use_quad;
        if (use_quad) {
            dev_exts.push_back(VK_KHR_SHADER_MAXIMAL_RECONVERGENCE_EXTENSION_NAME);
            dev_exts.push_back(VK_KHR_SHADER_QUAD_CONTROL_EXTENSION_NAME);
        }
    }
    VkPhysicalDeviceComputeShaderDerivativesFeaturesKHR csd{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COMPUTE_SHADER_DERIVATIVES_FEATURES_KHR};
    csd.computeDerivativeGroupQuads = csd_quads ? VK_TRUE : VK_FALSE;
    csd.computeDerivativeGroupLinear = csd_linear ? VK_TRUE : VK_FALSE;
    VkPhysicalDeviceShaderSubgroupUniformControlFlowFeaturesKHR sucf{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_SUBGROUP_UNIFORM_CONTROL_FLOW_FEATURES_KHR};
    sucf.shaderSubgroupUniformControlFlow = VK_TRUE;
    sucf.pNext = &csd;
    csd.pNext = &cbc;
    VkPhysicalDeviceDescriptorHeapFeaturesEXT dh{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_HEAP_FEATURES_EXT};
    dh.descriptorHeap = VK_TRUE;
    VkPhysicalDeviceRobustness2FeaturesKHR have_rb2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_KHR};
    {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &have_rb2};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
    }
    VkPhysicalDeviceRobustness2FeaturesKHR rb2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_KHR};
    rb2.nullDescriptor = VK_TRUE;
    // Console drops out-of-range image stores/atomics and returns 0 on out-of-range loads (read-xlat finding 1);
    // measured 0.0% compile/runtime overhead on RTX 5080 and RADV (defaultRobustnessImages is already R2).
    rb2.robustImageAccess2 = have_rb2.robustImageAccess2;
    // Phase 2 native buffer descriptors: enable robustBufferAccess2 alongside core robustBufferAccess so bounded
    // storage-buffer and texel-buffer descriptors return exact zero on OOB reads and drop OOB writes in hardware.
    rb2.robustBufferAccess2 = have_rb2.robustBufferAccess2;
    rb2.pNext = &dh;
    dh.pNext = caps_.uniform_control_flow ? static_cast<void*>(&sucf) : static_cast<void*>(&csd);
    if (caps_.mesh_shader) {
        msf.pNext = dh.pNext;
        dh.pNext = &msf;
    }
    ul.pNext = &rb2;
    if (caps_.image_int64_atomics) {
        ia64.pNext = ul.pNext;
        ul.pNext = &ia64;
    }
    if (bary.fragmentShaderBarycentric) {
        bary.pNext = ul.pNext;
        ul.pNext = &bary;
    }
    if (fma.shaderFmaFloat32) {
        fma.pNext = ul.pNext;
        ul.pNext = &fma;
    }
    if (quad.shaderQuadControl) {
        mrc.pNext = ul.pNext;
        quad.pNext = &mrc;
        ul.pNext = &quad;
    }
    // A constant depth bias in the depth format's exact unit (2^-n for an n-bit format), as the console applies it:
    // without it the RTX 5080 applies twice that for D24_UNORM_S8_UINT (measured 2026-11-24, the D16S8 check).
    // D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON in a console pipeline: overestimating conservative rasterisation.
    caps_.conservative_raster = has_device_extension(phys_, VK_EXT_CONSERVATIVE_RASTERIZATION_EXTENSION_NAME);
    if (caps_.conservative_raster)
        dev_exts.push_back(VK_EXT_CONSERVATIVE_RASTERIZATION_EXTENSION_NAME);
    // VK_EXT_depth_range_unrestricted + VK_KHR/EXT_depth_clamp_zero_one: together, Vulkan guarantees floating-point
    // depth fragments with depthClampEnable=FALSE remain unchanged across the full IEEE-754 float range (no viewport
    // [z_min, z_max] poison on D32_SFLOAT / D32_SFLOAT_S8_UINT depth-copy passes).
    caps_.depth_range_unrestricted_ext = has_device_extension(phys_, VK_EXT_DEPTH_RANGE_UNRESTRICTED_EXTENSION_NAME);
    if (caps_.depth_range_unrestricted_ext)
        dev_exts.push_back(VK_EXT_DEPTH_RANGE_UNRESTRICTED_EXTENSION_NAME);
    caps_.depth_clamp_zero_one_ext = false;
    VkPhysicalDeviceDepthClampZeroOneFeaturesKHR dczo{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLAMP_ZERO_ONE_FEATURES_KHR};
    const char* dczo_ext = has_device_extension(phys_, VK_KHR_DEPTH_CLAMP_ZERO_ONE_EXTENSION_NAME)
                               ? VK_KHR_DEPTH_CLAMP_ZERO_ONE_EXTENSION_NAME
                               : (has_device_extension(phys_, VK_EXT_DEPTH_CLAMP_ZERO_ONE_EXTENSION_NAME)
                                      ? VK_EXT_DEPTH_CLAMP_ZERO_ONE_EXTENSION_NAME
                                      : nullptr);
    if (dczo_ext) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &dczo};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.depth_clamp_zero_one_ext = dczo.depthClampZeroOne == VK_TRUE;
        dczo = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLAMP_ZERO_ONE_FEATURES_KHR};
        dczo.depthClampZeroOne = caps_.depth_clamp_zero_one_ext ? VK_TRUE : VK_FALSE;
        if (caps_.depth_clamp_zero_one_ext) {
            dev_exts.push_back(dczo_ext);
            dczo.pNext = ul.pNext;
            ul.pNext = &dczo;
        }
    }
    // VK_EXT_depth_clip_enable: D3D12 ALWAYS clamps depth to [MinDepth, MaxDepth] even when DepthClipEnable=TRUE;
    // core depthClampEnable=FALSE disables clamping as well as enabling clipping (vkd3d-proton state.c / dxvk).
    caps_.depth_clip_enable_ext = false;
    VkPhysicalDeviceDepthClipEnableFeaturesEXT dce{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLIP_ENABLE_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_DEPTH_CLIP_ENABLE_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &dce};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.depth_clip_enable_ext = dce.depthClipEnable == VK_TRUE;
        dce = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLIP_ENABLE_FEATURES_EXT};
        dce.depthClipEnable = caps_.depth_clip_enable_ext ? VK_TRUE : VK_FALSE;
        if (caps_.depth_clip_enable_ext) {
            dev_exts.push_back(VK_EXT_DEPTH_CLIP_ENABLE_EXTENSION_NAME);
            dce.pNext = ul.pNext;
            ul.pNext = &dce;
        }
    }
    const bool buffer_marker = has_device_extension(phys_, VK_AMD_BUFFER_MARKER_EXTENSION_NAME);
    if (buffer_marker)
        dev_exts.push_back(VK_AMD_BUFFER_MARKER_EXTENSION_NAME);
    VkPhysicalDeviceDepthBiasControlFeaturesEXT dbc{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_BIAS_CONTROL_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_DEPTH_BIAS_CONTROL_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &dbc};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.depth_bias_exact = dbc.depthBiasControl && dbc.depthBiasExact;
        dbc = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_BIAS_CONTROL_FEATURES_EXT};
        dbc.depthBiasControl = dbc.depthBiasExact = caps_.depth_bias_exact;
        if (caps_.depth_bias_exact) {
            dev_exts.push_back(VK_EXT_DEPTH_BIAS_CONTROL_EXTENSION_NAME);
            dbc.pNext = ul.pNext;
            ul.pNext = &dbc;
        }
    }
    // Copies between a depth plane and a colour image of the same texel (Image::storage_twin).
    VkPhysicalDeviceMaintenance8FeaturesKHR m8{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_8_FEATURES_KHR};
    if (has_device_extension(phys_, VK_KHR_MAINTENANCE_8_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &m8};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.copies_depth_and_colour = m8.maintenance8 == VK_TRUE;
        m8.pNext = nullptr;
        if (caps_.copies_depth_and_colour) {
            dev_exts.push_back(VK_KHR_MAINTENANCE_8_EXTENSION_NAME);
            m8.pNext = ul.pNext;
            ul.pNext = &m8;
        }
    }
    // Graphics pipeline libraries (areas/design/pipeline-miss.md): enabled on every card that offers it.
    VkPhysicalDeviceGraphicsPipelineLibraryFeaturesEXT gplf{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT};
    if (has_device_extension(phys_, VK_KHR_PIPELINE_LIBRARY_EXTENSION_NAME) &&
        has_device_extension(phys_, VK_EXT_GRAPHICS_PIPELINE_LIBRARY_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &gplf};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.gpl = gplf.graphicsPipelineLibrary == VK_TRUE;
        gplf = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT};
        gplf.graphicsPipelineLibrary = caps_.gpl ? VK_TRUE : VK_FALSE;
        if (caps_.gpl) {
            dev_exts.push_back(VK_KHR_PIPELINE_LIBRARY_EXTENSION_NAME);
            dev_exts.push_back(VK_EXT_GRAPHICS_PIPELINE_LIBRARY_EXTENSION_NAME);
            gplf.pNext = ul.pNext;
            ul.pNext = &gplf;
            VkPhysicalDeviceGraphicsPipelineLibraryPropertiesEXT gplp{
                VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_PROPERTIES_EXT};
            VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &gplp};
            vkGetPhysicalDeviceProperties2(phys_, &p2);
            caps_.gpl_fast_linking = gplp.graphicsPipelineLibraryFastLinking == VK_TRUE;
        }
    }
    // Indexed pipeline binary cache (areas/design/pipeline-miss.md, Phase C): enabled on cards that support it.
    VkPhysicalDevicePipelineBinaryFeaturesKHR pbf{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PIPELINE_BINARY_FEATURES_KHR};
    if (has_device_extension(phys_, VK_KHR_PIPELINE_BINARY_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &pbf};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.pipeline_binary = pbf.pipelineBinaries == VK_TRUE;
        pbf = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PIPELINE_BINARY_FEATURES_KHR};
        pbf.pipelineBinaries = caps_.pipeline_binary ? VK_TRUE : VK_FALSE;
        if (caps_.pipeline_binary) {
            dev_exts.push_back(VK_KHR_PIPELINE_BINARY_EXTENSION_NAME);
            pbf.pNext = ul.pNext;
            ul.pNext = &pbf;
        }
    }
    if (fsi.fragmentShaderPixelInterlock) {
        fsi.pNext = ul.pNext;
        ul.pNext = &fsi;
    }
    // Native Vulkan ray tracing (always auto-probed): a device without the extensions or features runs without it
    // (gpu.degraded type=missing_native_rt) so non-RT unit tests continue to run on software/non-RT devices.
    VkPhysicalDeviceAccelerationStructureFeaturesKHR asf{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR};
    VkPhysicalDeviceRayQueryFeaturesKHR rqf{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR};
    VkPhysicalDeviceRayTracingPositionFetchFeaturesKHR pff{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR};
    {
        const bool has_rt = has_device_extension(phys_, VK_KHR_DEFERRED_HOST_OPERATIONS_EXTENSION_NAME) &&
                            has_device_extension(phys_, VK_KHR_ACCELERATION_STRUCTURE_EXTENSION_NAME) &&
                            has_device_extension(phys_, VK_KHR_RAY_QUERY_EXTENSION_NAME);
        if (has_rt) {
            const bool has_pos_ext = has_device_extension(phys_, VK_KHR_RAY_TRACING_POSITION_FETCH_EXTENSION_NAME);
            asf.pNext = &rqf;
            rqf.pNext = has_pos_ext ? static_cast<void*>(&pff) : nullptr;
            VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &asf};
            vkGetPhysicalDeviceFeatures2(phys_, &have);
            if (asf.accelerationStructure == VK_TRUE && rqf.rayQuery == VK_TRUE) {
                caps_.native_rt = true;
                caps_.native_rt_position_fetch = has_pos_ext && (pff.rayTracingPositionFetch == VK_TRUE);
                asf = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR};
                asf.accelerationStructure = VK_TRUE;
                rqf = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR};
                rqf.rayQuery = VK_TRUE;
                dev_exts.push_back(VK_KHR_DEFERRED_HOST_OPERATIONS_EXTENSION_NAME);
                dev_exts.push_back(VK_KHR_ACCELERATION_STRUCTURE_EXTENSION_NAME);
                dev_exts.push_back(VK_KHR_RAY_QUERY_EXTENSION_NAME);
                if (caps_.native_rt_position_fetch) {
                    pff = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR};
                    pff.rayTracingPositionFetch = VK_TRUE;
                    dev_exts.push_back(VK_KHR_RAY_TRACING_POSITION_FETCH_EXTENSION_NAME);
                    pff.pNext = ul.pNext;
                    rqf.pNext = &pff;
                } else {
                    rqf.pNext = ul.pNext;
                }
                asf.pNext = &rqf;
                ul.pNext = &asf;
            }
        }
        if (!caps_.native_rt)
            DIAG(gpu_degraded, "type=missing_native_rt");
    }
    // Native variable-rate shading, opt-in (DeviceConfig::enable_vrs, GFX_VRS=1): D3D12 RSSetShadingRate's base rate as
    // the pipeline fragment size (vk_translate_draws.cpp). Only pipelineFragmentShadingRate: the translator writes no
    // PrimitiveShadingRateKHR and binds no shading-rate attachment, so both combiners' other operand is 1x1 and the
    // translator folds them. In enabled_ (enables() names it) but not in the store's device hash (vk_init.cpp): it
    // changes only graphics libraries' dynamic state, which their store keys carry.
    VkPhysicalDeviceFragmentShadingRateFeaturesKHR fsr{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR};
    bool vrs = false;
    if (config_.device.enable_vrs) {
        if (has_device_extension(phys_, VK_KHR_FRAGMENT_SHADING_RATE_EXTENSION_NAME)) {
            VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &fsr};
            vkGetPhysicalDeviceFeatures2(phys_, &have);
            vrs = fsr.pipelineFragmentShadingRate == VK_TRUE;
        }
        fsr = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR};
        if (vrs) {
            fsr.pipelineFragmentShadingRate = VK_TRUE;
            dev_exts.push_back(VK_KHR_FRAGMENT_SHADING_RATE_EXTENSION_NAME);
            fsr.pNext = ul.pNext;
            ul.pNext = &fsr;
        } else {
            DIAG(gpu_degraded, "type=missing_vrs");
        }
    }
    VkPhysicalDeviceVulkan13Features f13{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
    f13.pNext = unified_layouts ? static_cast<void*>(&ul) : ul.pNext;
    f13.dynamicRendering = VK_TRUE;
    f13.synchronization2 = VK_TRUE;
    f13.pipelineCreationCacheControl = VK_TRUE; // FAIL_ON_PIPELINE_COMPILE_REQUIRED: whether the driver's cache had it
    // Wave-64 programs run as two 32-lane halves joined through group-shared memory (translator.md): the layer
    // creates compute, task and mesh stages with REQUIRE_FULL_SUBGROUPS so each half is one whole subgroup.
    f13.subgroupSizeControl = VK_TRUE;
    f13.computeFullSubgroups = VK_TRUE;
    // A mesh module states its workgroup by constant id (LocalSizeId, the form glslc gives a mesh stage).
    f13.maintenance4 = VK_TRUE;
    // Pixel stages on the rebuilt IR path (translator v30) lower kill/discard to OpDemoteToHelperInvocation.
    f13.shaderDemoteToHelperInvocation = VK_TRUE;
    // A vertex shell's v0 is the vertex index less its base (translator 5.4: gl_VertexIndex - gl_BaseVertex).
    VkPhysicalDeviceVulkan11Features f11{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES};
    f11.pNext = &f13;
    f11.shaderDrawParameters = VK_TRUE;
    f11.storageBuffer16BitAccess = storage16;
    f11.storageInputOutput16 = caps_.storage_io16 ? VK_TRUE : VK_FALSE;
    VkPhysicalDeviceVulkan12Features f12{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES};
    f12.pNext = &f11;
    f12.timelineSemaphore = VK_TRUE;
    f12.bufferDeviceAddress = VK_TRUE;
    f12.drawIndirectCount = VK_TRUE;
    f12.hostQueryReset = VK_TRUE; // query heaps start reset (a resolve of an unwritten query reads zeros)
    // Translated programs index the bindless arrays (set 0 / set 1 binding 0) by values that vary per lane.
    f12.runtimeDescriptorArray = VK_TRUE;
    f12.scalarBlockLayout = VK_TRUE; // design 5.12: the table blocks are arrays of dwords
    f12.shaderSampledImageArrayNonUniformIndexing = VK_TRUE;
    f12.shaderStorageImageArrayNonUniformIndexing = VK_TRUE;
    f12.shaderStorageBufferArrayNonUniformIndexing = ssbo_nonuniform ? VK_TRUE : VK_FALSE;
    f12.shaderUniformTexelBufferArrayDynamicIndexing = utexel_dyn ? VK_TRUE : VK_FALSE;
    f12.shaderUniformTexelBufferArrayNonUniformIndexing = utexel_nonuniform ? VK_TRUE : VK_FALSE;
    f12.shaderStorageTexelBufferArrayDynamicIndexing = stexel_dyn ? VK_TRUE : VK_FALSE;
    f12.shaderStorageTexelBufferArrayNonUniformIndexing = stexel_nonuniform ? VK_TRUE : VK_FALSE;
    f12.shaderFloat16 = float16;
    f12.shaderInt8 = int8;
    f12.storageBuffer8BitAccess = storage8;
    f12.shaderOutputLayer = caps_.shader_output_layer ? VK_TRUE : VK_FALSE;
    caps_.vulkan_memory_model_ok = false;
    if (has_vmm) {
        f12.vulkanMemoryModel = VK_TRUE;
        f12.vulkanMemoryModelDeviceScope = VK_TRUE;
        caps_.vulkan_memory_model_ok = true;
    }
    // Hardware shader extensions: VK_NV_raw_access_chains and VK_NV/EXT_shader_subgroup_partitioned are enabled
    // unconditionally whenever supported by the device.
    caps_.raw_access_chains_ok = false;
    caps_.subgroup_partitioned_ok = false;
    VkPhysicalDeviceRawAccessChainsFeaturesNV rac{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAW_ACCESS_CHAINS_FEATURES_NV};
    if (has_device_extension(phys_, VK_NV_RAW_ACCESS_CHAINS_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &rac};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.raw_access_chains_ok = rac.shaderRawAccessChains == VK_TRUE;
        rac = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAW_ACCESS_CHAINS_FEATURES_NV};
        if (caps_.raw_access_chains_ok) {
            rac.shaderRawAccessChains = VK_TRUE;
            dev_exts.push_back(VK_NV_RAW_ACCESS_CHAINS_EXTENSION_NAME);
            rac.pNext = ul.pNext;
            ul.pNext = &rac;
        }
    }
    {
        const bool has_nv_part = has_device_extension(phys_, VK_NV_SHADER_SUBGROUP_PARTITIONED_EXTENSION_NAME);
        const bool has_ext_part = has_device_extension(phys_, VK_EXT_SHADER_SUBGROUP_PARTITIONED_EXTENSION_NAME);
        if (has_nv_part || has_ext_part) {
            VkPhysicalDeviceSubgroupProperties sg_props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES};
            VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &sg_props};
            vkGetPhysicalDeviceProperties2(phys_, &p2);
            if (sg_props.supportedOperations & VK_SUBGROUP_FEATURE_PARTITIONED_BIT_NV) {
                caps_.subgroup_partitioned_ok = true;
                dev_exts.push_back(has_nv_part ? VK_NV_SHADER_SUBGROUP_PARTITIONED_EXTENSION_NAME
                                               : VK_EXT_SHADER_SUBGROUP_PARTITIONED_EXTENSION_NAME);
            }
        }
    }
    // The GPU detile's storage path binds its views as push descriptors (gpu_detile.h); core in Vulkan 1.4.
    VkPhysicalDeviceVulkan14Features f14{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_4_FEATURES};
    f14.pNext = &f12;
    f14.pushDescriptor = VK_TRUE;
    VkPhysicalDeviceDriverProperties drv_props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    {
        VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &drv_props};
        vkGetPhysicalDeviceProperties2(phys_, &p2);
    }
    const bool is_nv_proprietary = (drv_props.driverID == VK_DRIVER_ID_NVIDIA_PROPRIETARY);
    const uint32_t nv_major = is_nv_proprietary ? ((phys_props_.driverVersion >> 22) & 0x3FFu) : 0u;
    const bool nv_wsi_ok = !is_nv_proprietary || nv_major >= 595u;
    VkPhysicalDeviceFeatures2 f2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2};
    f2.pNext = &f14;
    // Bounded native storage/texel buffer descriptors (Phase 2).
    f2.features.robustBufferAccess = robust_buf ? VK_TRUE : VK_FALSE;
    // Pipeline statistics in the D3D12 order need every counter (geometry and tessellation ones included).
    f2.features.pipelineStatisticsQuery = VK_TRUE;
    // Occlusion queries (type 0, q23) are begun precise, as D3D12's are.
    f2.features.occlusionQueryPrecise = VK_TRUE;
    f2.features.geometryShader = VK_TRUE;
    f2.features.shaderClipDistance = VK_TRUE; // rect lists: the geometry stage cuts its triangle with two of them
    f2.features.tessellationShader = VK_TRUE;
    f2.features.shaderInt64 = VK_TRUE;
    f2.features.shaderInt16 = int16;
    f2.features.shaderFloat64 = float64;
    f2.features.depthBounds = VK_TRUE;
    // D3D's DepthClipEnable = FALSE (the clear's raster state, q22) is no clipping with depth clamped to the viewport.
    f2.features.depthClamp = VK_TRUE;
    // D3D's DepthBiasClamp, passed through as Vulkan's depthBiasClamp (VUID-VkDepthBiasInfoEXT-depthBiasClamp-08950).
    f2.features.depthBiasClamp = VK_TRUE;
    // D3D12 draws with up to 16 viewport and scissor pairs (list slots 21 and 22).
    f2.features.multiViewport = VK_TRUE;
    f2.features.multiDrawIndirect = VK_TRUE;
    f2.features.sampleRateShading = VK_TRUE;
    f2.features.samplerAnisotropy = VK_TRUE;
    f2.features.imageCubeArray = VK_TRUE;
    f2.features.textureCompressionBC = VK_TRUE;
    f2.features.independentBlend = VK_TRUE;
    f2.features.dualSrcBlend = VK_TRUE;
    {
        VkPhysicalDeviceFeatures core_feats{};
        vkGetPhysicalDeviceFeatures(phys_, &core_feats);
        caps_.logic_op = core_feats.logicOp == VK_TRUE;
        f2.features.logicOp = caps_.logic_op ? VK_TRUE : VK_FALSE;
    }
    f2.features.shaderStorageImageReadWithoutFormat = VK_TRUE;
    f2.features.shaderStorageImageWriteWithoutFormat = VK_TRUE;
    f2.features.fragmentStoresAndAtomics = frag_stores;
    f2.features.vertexPipelineStoresAndAtomics = vert_stores;
    f2.features.shaderResourceMinLod = min_lod;
    memory::DeviceRequirements mem_reqs;
    mem_reqs.add(phys_, dev_exts, f2.features, f12);
    native_buffer_caps_.robust_buffer_access = f2.features.robustBufferAccess == VK_TRUE;
    native_buffer_caps_.robust_buffer_access2 = rb2.robustBufferAccess2 == VK_TRUE;
    native_buffer_caps_.null_descriptor = rb2.nullDescriptor == VK_TRUE;
    native_buffer_caps_.storage_buffer_nonuniform = ssbo_nonuniform;
    native_buffer_caps_.uniform_texel_dynamic = utexel_dyn;
    native_buffer_caps_.uniform_texel_nonuniform = utexel_nonuniform;
    native_buffer_caps_.storage_texel_dynamic = stexel_dyn;
    native_buffer_caps_.storage_texel_nonuniform = stexel_nonuniform;
    enabled_.assign(dev_exts.begin(), dev_exts.end());
    for (auto [on, name] :
         {std::pair{f2.features.shaderInt64, "shaderInt64"},
          std::pair{f2.features.shaderFloat64, "shaderFloat64"},
          std::pair{f2.features.shaderInt16, "shaderInt16"},
          std::pair{f12.shaderFloat16, "shaderFloat16"},
          std::pair{f12.shaderInt8, "shaderInt8"},
          std::pair{f12.storageBuffer8BitAccess, "storageBuffer8BitAccess"},
          std::pair{f11.storageBuffer16BitAccess, "storageBuffer16BitAccess"},
          std::pair{f2.features.shaderClipDistance, "shaderClipDistance"},
          std::pair{f12.bufferDeviceAddress, "bufferDeviceAddress"},
          std::pair{f12.runtimeDescriptorArray, "runtimeDescriptorArray"},
          std::pair{f2.features.fragmentStoresAndAtomics, "fragmentStoresAndAtomics"},
          std::pair{f2.features.vertexPipelineStoresAndAtomics, "vertexPipelineStoresAndAtomics"},
          std::pair{f2.features.shaderResourceMinLod, "shaderResourceMinLod"},
          std::pair{f2.features.robustBufferAccess, "robustBufferAccess"},
          std::pair{rb2.robustBufferAccess2, "robustBufferAccess2"},
          std::pair{rb2.nullDescriptor, "nullDescriptor"},
          std::pair{f12.shaderStorageBufferArrayNonUniformIndexing, "shaderStorageBufferArrayNonUniformIndexing"},
          std::pair{f12.shaderUniformTexelBufferArrayDynamicIndexing, "shaderUniformTexelBufferArrayDynamicIndexing"},
          std::pair{f12.shaderUniformTexelBufferArrayNonUniformIndexing,
                    "shaderUniformTexelBufferArrayNonUniformIndexing"},
          std::pair{f12.shaderStorageTexelBufferArrayDynamicIndexing, "shaderStorageTexelBufferArrayDynamicIndexing"},
          std::pair{f12.shaderStorageTexelBufferArrayNonUniformIndexing,
                    "shaderStorageTexelBufferArrayNonUniformIndexing"}})
        if (on)
            enabled_.emplace_back(name);
    // VK_KHR_calibrated_timestamps (or VK_EXT_calibrated_timestamps fallback; DEVICE + CLOCK_MONOTONIC or
    // QUERY_PERFORMANCE_COUNTER): the GPU timeline's map from GPU ticks to the CPU clock (gpu_timeline.h), and present
    // timing's. After enabled_ is taken: it changes no pipeline.
    profile_.calibrated_timestamps = profile_.calibrated_domains = false;
    profile_.calibrated_host_domain = VK_TIME_DOMAIN_CLOCK_MONOTONIC_KHR;
    const bool has_cal_khr = has_device_extension(phys_, VK_KHR_CALIBRATED_TIMESTAMPS_EXTENSION_NAME);
    const bool has_cal_ext = !has_cal_khr && has_device_extension(phys_, VK_EXT_CALIBRATED_TIMESTAMPS_EXTENSION_NAME);
    if (has_cal_khr || has_cal_ext) {
        profile_.calibrated_timestamps = true;
        auto domains_of = reinterpret_cast<PFN_vkGetPhysicalDeviceCalibrateableTimeDomainsKHR>(
            vkGetInstanceProcAddr(instance_, has_cal_khr ? "vkGetPhysicalDeviceCalibrateableTimeDomainsKHR"
                                                         : "vkGetPhysicalDeviceCalibrateableTimeDomainsEXT"));
        uint32_t n = 0;
        if (domains_of && domains_of(phys_, &n, nullptr) == VK_SUCCESS) {
            std::vector<VkTimeDomainKHR> domains(n);
            domains_of(phys_, &n, domains.data());
            const auto has = [&](VkTimeDomainKHR d) {
                return std::find(domains.begin(), domains.end(), d) != domains.end();
            };
            if (has(VK_TIME_DOMAIN_CLOCK_MONOTONIC_KHR)) {
                profile_.calibrated_host_domain = VK_TIME_DOMAIN_CLOCK_MONOTONIC_KHR;
                profile_.calibrated_domains = has(VK_TIME_DOMAIN_DEVICE_KHR);
            } else if (has(VK_TIME_DOMAIN_QUERY_PERFORMANCE_COUNTER_KHR)) {
                profile_.calibrated_host_domain = VK_TIME_DOMAIN_QUERY_PERFORMANCE_COUNTER_KHR;
                profile_.calibrated_domains = has(VK_TIME_DOMAIN_DEVICE_KHR);
            }
        }
        dev_exts.push_back(has_cal_khr ? VK_KHR_CALIBRATED_TIMESTAMPS_EXTENSION_NAME
                                       : VK_EXT_CALIBRATED_TIMESTAMPS_EXTENSION_NAME);
    }
    // Presentation timing (vk_present_timing.h) and swapchain maintenance (vk_swapchain_maint.h), after enabled_ is
    // taken: enabled_ keys the pipeline store, and neither changes any pipeline. Gate on NV >= 595 per vkd3d-proton.
    present_->timing_ok = surface_ && nv_wsi_ok && PresentTiming::supported(phys_, surface_);
    if (present_->timing_ok)
        present_->timing.enable(dev_exts, f2.pNext);
    const bool swapchain_maint_ok =
        surface_ && nv_wsi_ok &&
        present_->swapchain_maint.enable_device(phys_, present_->surface_maint_ext, dev_exts, f2.pNext);
    // VK_KHR/EXT_present_mode_fifo_latest_ready (tear-free low-latency VSync; after enabled_ so PipelineBinaryStore
    // keys are untouched).
    present_->fifo_latest_ready_ok = false;
    VkPhysicalDevicePresentModeFifoLatestReadyFeaturesKHR fifo_lr_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_MODE_FIFO_LATEST_READY_FEATURES_KHR};
    if (surface_) {
        const char* flr_ext = nullptr;
        if (has_device_extension(phys_, VK_KHR_PRESENT_MODE_FIFO_LATEST_READY_EXTENSION_NAME))
            flr_ext = VK_KHR_PRESENT_MODE_FIFO_LATEST_READY_EXTENSION_NAME;
        else if (has_device_extension(phys_, VK_EXT_PRESENT_MODE_FIFO_LATEST_READY_EXTENSION_NAME))
            flr_ext = VK_EXT_PRESENT_MODE_FIFO_LATEST_READY_EXTENSION_NAME;
        if (flr_ext) {
            VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &fifo_lr_feat};
            vkGetPhysicalDeviceFeatures2(phys_, &have);
            if (fifo_lr_feat.presentModeFifoLatestReady == VK_TRUE) {
                fifo_lr_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_MODE_FIFO_LATEST_READY_FEATURES_KHR};
                fifo_lr_feat.presentModeFifoLatestReady = VK_TRUE;
                fifo_lr_feat.pNext = f2.pNext;
                f2.pNext = &fifo_lr_feat;
                dev_exts.push_back(flr_ext);
                present_->fifo_latest_ready_ok = true;
            }
        }
    }
    // VK_KHR_ray_tracing_maintenance1 (separate ACCELERATION_STRUCTURE_COPY_BIT_KHR stage so BLAS compaction copies
    // can overlap BVH builds): after enabled_ is taken because it never changes compiled shader binaries.
    VkPhysicalDeviceRayTracingMaintenance1FeaturesKHR rtm1{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_MAINTENANCE_1_FEATURES_KHR};
    caps_.native_rt_maintenance1 = false;
    if (caps_.native_rt && has_device_extension(phys_, VK_KHR_RAY_TRACING_MAINTENANCE_1_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &rtm1};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.native_rt_maintenance1 = rtm1.rayTracingMaintenance1 == VK_TRUE;
        rtm1 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_MAINTENANCE_1_FEATURES_KHR};
        rtm1.rayTracingMaintenance1 = caps_.native_rt_maintenance1 ? VK_TRUE : VK_FALSE;
        if (caps_.native_rt_maintenance1) {
            rtm1.pNext = f2.pNext;
            f2.pNext = &rtm1;
            dev_exts.push_back(VK_KHR_RAY_TRACING_MAINTENANCE_1_EXTENSION_NAME);
        }
    }
    // VK_EXT_image_view_min_lod (D3D12 SRV ResourceMinLODClamp): after enabled_ is taken because it affects only image
    // views and resource descriptors, never shaders or compiled pipelines in PipelineBinaryStore.
    VkPhysicalDeviceImageViewMinLodFeaturesEXT iv_min_lod{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_IMAGE_VIEW_MIN_LOD_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &iv_min_lod};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        caps_.has_image_view_min_lod = iv_min_lod.minLod == VK_TRUE;
        iv_min_lod = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT};
        iv_min_lod.minLod = caps_.has_image_view_min_lod ? VK_TRUE : VK_FALSE;
        if (caps_.has_image_view_min_lod) {
            iv_min_lod.pNext = f2.pNext;
            f2.pNext = &iv_min_lod;
            dev_exts.push_back(VK_EXT_IMAGE_VIEW_MIN_LOD_EXTENSION_NAME);
        }
    }
    // Diagnostic fault reporting extensions, also after enabled_ so they never invalidate the pipeline store.
    // VK_EXT_device_fault has zero runtime overhead (queried only after VK_ERROR_DEVICE_LOST).
    // VK_NV_device_diagnostic_checkpoints is opt-in via GFX_FAULT_CHECKPOINTS=1.
    bool device_fault_ext = false;
    VkPhysicalDeviceFaultFeaturesEXT fault_feat{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FAULT_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_DEVICE_FAULT_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &fault_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (fault_feat.deviceFault == VK_TRUE) {
            device_fault_ext = true;
            fault_feat.deviceFaultVendorBinary = VK_FALSE;
            fault_feat.pNext = f2.pNext;
            f2.pNext = &fault_feat;
            dev_exts.push_back(VK_EXT_DEVICE_FAULT_EXTENSION_NAME);
        }
    }
    const bool nv_checkpoints_ext =
        config_.fault.checkpoints && has_device_extension(phys_, VK_NV_DEVICE_DIAGNOSTIC_CHECKPOINTS_EXTENSION_NAME);
    if (nv_checkpoints_ext)
        dev_exts.push_back(VK_NV_DEVICE_DIAGNOSTIC_CHECKPOINTS_EXTENSION_NAME);
    VkPhysicalDeviceAddressBindingReportFeaturesEXT abr{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ADDRESS_BINDING_REPORT_FEATURES_EXT};
    if (fault_diag && addr_messenger_ &&
        has_device_extension(phys_, VK_EXT_DEVICE_ADDRESS_BINDING_REPORT_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &abr};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (abr.reportAddressBinding == VK_TRUE) {
            abr = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ADDRESS_BINDING_REPORT_FEATURES_EXT};
            abr.reportAddressBinding = VK_TRUE;
            abr.pNext = f2.pNext;
            f2.pNext = &abr;
            dev_exts.push_back(VK_EXT_DEVICE_ADDRESS_BINDING_REPORT_EXTENSION_NAME);
        }
    }

    // Opt-in NGX DLSS device extensions: merged AFTER enabled_ is taken so PipelineBinaryStore's device_enable_hash_
    // is never perturbed and zero extra extensions are added when SR, FG, and NR are all Off.
    std::vector<std::string> ngx_dev_exts_storage;
    if ((config_.dlss_sr_mode != DlssSrMode::Off || config_.dlss_fg_mode != DlssFgMode::Off || config_.dlss_nr) &&
        (NgxDlss::available() || config_.dlss_nr)) {
        const bool include_fg = (config_.dlss_fg_mode != DlssFgMode::Off);
        const bool include_rr = config_.dlss_rr && (config_.dlss_sr_mode != DlssSrMode::Off);
        const bool include_nr = config_.dlss_nr;
        std::vector<std::string> ngx_inst_unused;
        std::string ngx_diag;
        if (NgxDlss::query_required_extensions(instance_, phys_, resolve_dlss_feature_dir(), ngx_inst_unused,
                                               ngx_dev_exts_storage, resolve_dlss_data_dir(), include_fg, &ngx_diag,
                                               include_rr, include_nr)) {
            for (const auto& ext : ngx_dev_exts_storage) {
                if (has_device_extension(phys_, ext.c_str()) && !has_cstr_ext(dev_exts, ext.c_str()))
                    dev_exts.push_back(ext.c_str());
            }
        } else {
            char quoted[768];
            DIAG(gpu_dlss_failed, "type=device_extensions text=%s",
                 diag::quote(quoted, sizeof quoted, ngx_diag.c_str()));
        }
    }

    nvperf_.add_device_extensions(instance_, phys_, dev_exts); // after enabled_: no pipeline depends on them

    // VK_EXT_hdr_metadata (HDR10 ST.2086 mastering metadata; after enabled_ so PipelineBinaryStore keys are untouched).
    present_->hdr_metadata_ext = false;
    if (surface_ && present_->swapchain_colorspace_ext &&
        has_device_extension(phys_, VK_EXT_HDR_METADATA_EXTENSION_NAME)) {
        dev_exts.push_back(VK_EXT_HDR_METADATA_EXTENSION_NAME);
        present_->hdr_metadata_ext = true;
    }
    // VK_NV_low_latency2 (NVIDIA Reflex, on by default; after enabled_ so PipelineBinaryStore keys are untouched).
    // Also enables VK_KHR_present_id when present_->timing did not already enable VK_KHR_present_id2.
    const bool low_latency_ext = surface_ && low_latency_.enable_device(phys_, config_.display.low_latency, dev_exts,
                                                                        f2.pNext, present_->timing_ok);

    // Blackwell hardware Flip Metering (VK_NV_present_metering; after enabled_ so PipelineBinaryStore keys are
    // untouched). Used only when DLSS FG/MFG is active and opt-in GFX_PRESENT_METERING is enabled.
    present_metering_ext_ = false;
    VkPhysicalDevicePresentMeteringFeaturesNV pm_feat{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_METERING_FEATURES_NV};
    if (surface_ && config_.display.present_metering && config_.dlss_fg_mode != DlssFgMode::Off &&
        has_device_extension(phys_, VK_NV_PRESENT_METERING_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &pm_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (pm_feat.presentMetering == VK_TRUE) {
            pm_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_METERING_FEATURES_NV};
            pm_feat.presentMetering = VK_TRUE;
            pm_feat.pNext = f2.pNext;
            f2.pNext = &pm_feat;
            if (!has_cstr_ext(dev_exts, VK_NV_PRESENT_METERING_EXTENSION_NAME))
                dev_exts.push_back(VK_NV_PRESENT_METERING_EXTENSION_NAME);
            present_metering_ext_ = true;
        }
    }

    // Sampler correctness extensions (after enabled_: never perturb PipelineBinaryStore keys):
    // 1. VK_EXT_non_seamless_cube_map (honors RDNA2 SQ_IMG_SAMP_WORD0::DISABLE_CUBE_WRAP)
    caps_.non_seamless_cube_map_ext = false;
    VkPhysicalDeviceNonSeamlessCubeMapFeaturesEXT nscm_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_NON_SEAMLESS_CUBE_MAP_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_NON_SEAMLESS_CUBE_MAP_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &nscm_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (nscm_feat.nonSeamlessCubeMap == VK_TRUE) {
            nscm_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_NON_SEAMLESS_CUBE_MAP_FEATURES_EXT};
            nscm_feat.nonSeamlessCubeMap = VK_TRUE;
            nscm_feat.pNext = f2.pNext;
            f2.pNext = &nscm_feat;
            dev_exts.push_back(VK_EXT_NON_SEAMLESS_CUBE_MAP_EXTENSION_NAME);
            caps_.non_seamless_cube_map_ext = true;
        }
    }
    // 2. VK_EXT_border_color_swizzle (correct custom border colors on swizzled formats like BGRA/A8/depth)
    caps_.border_color_swizzle_ext = false;
    VkPhysicalDeviceBorderColorSwizzleFeaturesEXT bcs_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BORDER_COLOR_SWIZZLE_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_BORDER_COLOR_SWIZZLE_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &bcs_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (bcs_feat.borderColorSwizzle == VK_TRUE && bcs_feat.borderColorSwizzleFromImage == VK_TRUE) {
            bcs_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BORDER_COLOR_SWIZZLE_FEATURES_EXT};
            bcs_feat.borderColorSwizzle = VK_TRUE;
            bcs_feat.borderColorSwizzleFromImage = VK_TRUE;
            bcs_feat.pNext = f2.pNext;
            f2.pNext = &bcs_feat;
            dev_exts.push_back(VK_EXT_BORDER_COLOR_SWIZZLE_EXTENSION_NAME);
            caps_.border_color_swizzle_ext = true;
        }
    }

    // Tier 2 non-shader device extensions (after enabled_ so PipelineBinaryStore device_enable_hash_ is untouched):
    // 1. VK_EXT_zero_initialize_device_memory (kernel/driver zero-cleared allocations on fresh slabs).
    caps_.zero_init_device_memory_ok = false;
    VkPhysicalDeviceZeroInitializeDeviceMemoryFeaturesEXT zero_mem_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ZERO_INITIALIZE_DEVICE_MEMORY_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_ZERO_INITIALIZE_DEVICE_MEMORY_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &zero_mem_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (zero_mem_feat.zeroInitializeDeviceMemory == VK_TRUE) {
            zero_mem_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ZERO_INITIALIZE_DEVICE_MEMORY_FEATURES_EXT};
            zero_mem_feat.zeroInitializeDeviceMemory = VK_TRUE;
            zero_mem_feat.pNext = f2.pNext;
            f2.pNext = &zero_mem_feat;
            dev_exts.push_back(VK_EXT_ZERO_INITIALIZE_DEVICE_MEMORY_EXTENSION_NAME);
            caps_.zero_init_device_memory_ok = true;
        }
    }
    // 2. VK_KHR_copy_memory_indirect / VK_NV_copy_memory_indirect (GPU-side batched indirect memory copies).
    bool copy_indirect_khr = false;
    bool copy_indirect_nv = false;
    caps_.copy_memory_indirect_queues = 0;
    VkPhysicalDeviceCopyMemoryIndirectFeaturesKHR cmi_khr{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_FEATURES_KHR};
    VkPhysicalDeviceCopyMemoryIndirectFeaturesNV cmi_nv{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_FEATURES_NV};
    if (has_device_extension(phys_, VK_KHR_COPY_MEMORY_INDIRECT_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &cmi_khr};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (cmi_khr.indirectMemoryCopy == VK_TRUE) {
            VkPhysicalDeviceCopyMemoryIndirectPropertiesKHR cmi_props{
                VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_PROPERTIES_KHR};
            VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &cmi_props};
            vkGetPhysicalDeviceProperties2(phys_, &p2);
            cmi_khr = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_FEATURES_KHR};
            cmi_khr.indirectMemoryCopy = VK_TRUE;
            cmi_khr.pNext = f2.pNext;
            f2.pNext = &cmi_khr;
            dev_exts.push_back(VK_KHR_COPY_MEMORY_INDIRECT_EXTENSION_NAME);
            caps_.copy_memory_indirect_queues = cmi_props.supportedQueues;
            copy_indirect_khr = true;
        }
    } else if (has_device_extension(phys_, VK_NV_COPY_MEMORY_INDIRECT_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &cmi_nv};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (cmi_nv.indirectCopy == VK_TRUE) {
            VkPhysicalDeviceCopyMemoryIndirectPropertiesNV cmi_props{
                VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_PROPERTIES_NV};
            VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &cmi_props};
            vkGetPhysicalDeviceProperties2(phys_, &p2);
            cmi_nv = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_FEATURES_NV};
            cmi_nv.indirectCopy = VK_TRUE;
            cmi_nv.pNext = f2.pNext;
            f2.pNext = &cmi_nv;
            dev_exts.push_back(VK_NV_COPY_MEMORY_INDIRECT_EXTENSION_NAME);
            caps_.copy_memory_indirect_queues = cmi_props.supportedQueues;
            copy_indirect_nv = true;
        }
    }

    // 3. VK_KHR_maintenance11 (Texture1D/2D <-> Array single-layer descriptor aliasing, fixes NV reinterpretation bug).
    caps_.maintenance11_ok = false;
    VkPhysicalDeviceMaintenance11FeaturesKHR maint11_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_11_FEATURES_KHR};
    if (has_device_extension(phys_, VK_KHR_MAINTENANCE_11_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &maint11_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (maint11_feat.maintenance11 == VK_TRUE) {
            maint11_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_11_FEATURES_KHR};
            maint11_feat.maintenance11 = VK_TRUE;
            maint11_feat.pNext = f2.pNext;
            f2.pNext = &maint11_feat;
            dev_exts.push_back(VK_KHR_MAINTENANCE_11_EXTENSION_NAME);
            caps_.maintenance11_ok = true;
        }
    }
    // 4. VK_EXT_dynamic_rendering_unused_attachments (allow mismatched/unused attachment slots in dynamic rendering).
    caps_.unused_attachments_ok = false;
    VkPhysicalDeviceDynamicRenderingUnusedAttachmentsFeaturesEXT unused_att_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_UNUSED_ATTACHMENTS_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_DYNAMIC_RENDERING_UNUSED_ATTACHMENTS_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &unused_att_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        if (unused_att_feat.dynamicRenderingUnusedAttachments == VK_TRUE) {
            unused_att_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_UNUSED_ATTACHMENTS_FEATURES_EXT};
            unused_att_feat.dynamicRenderingUnusedAttachments = VK_TRUE;
            unused_att_feat.pNext = f2.pNext;
            f2.pNext = &unused_att_feat;
            dev_exts.push_back(VK_EXT_DYNAMIC_RENDERING_UNUSED_ATTACHMENTS_EXTENSION_NAME);
            caps_.unused_attachments_ok = true;
        }
    }
    // 5. VK_EXT_extended_dynamic_state3 (+ VK_EXT_extended_dynamic_state2 logicOp) for Fragment-Output GPL collapse:
    //    moves blend enable/equation, color write mask, alpha-to-coverage, logic-op enable (and logicOp / sampleMask
    //    when supported) to lazy draw-time dynamic state so FO GPL libraries deduplicate purely by attachment formats
    //    and sample count. After enabled_ so PR/FS/compute PipelineBinaryStore keys stay untouched.
    caps_.eds3_fo_dynamic = false;
    caps_.eds3_sample_mask = false;
    caps_.eds2_logic_op = false;
    VkPhysicalDeviceExtendedDynamicState3FeaturesEXT eds3_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_3_FEATURES_EXT};
    VkPhysicalDeviceExtendedDynamicState2FeaturesEXT eds2_feat{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_2_FEATURES_EXT};
    if (has_device_extension(phys_, VK_EXT_EXTENDED_DYNAMIC_STATE_3_EXTENSION_NAME)) {
        VkPhysicalDeviceFeatures2 have{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &eds3_feat};
        vkGetPhysicalDeviceFeatures2(phys_, &have);
        const bool core_fo_ok = eds3_feat.extendedDynamicState3AlphaToCoverageEnable == VK_TRUE &&
                                eds3_feat.extendedDynamicState3LogicOpEnable == VK_TRUE &&
                                eds3_feat.extendedDynamicState3ColorBlendEnable == VK_TRUE &&
                                eds3_feat.extendedDynamicState3ColorBlendEquation == VK_TRUE &&
                                eds3_feat.extendedDynamicState3ColorWriteMask == VK_TRUE;
        if (core_fo_ok) {
            const bool sm_ok = eds3_feat.extendedDynamicState3SampleMask == VK_TRUE;
            eds3_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_3_FEATURES_EXT};
            eds3_feat.extendedDynamicState3AlphaToCoverageEnable = VK_TRUE;
            eds3_feat.extendedDynamicState3LogicOpEnable = VK_TRUE;
            eds3_feat.extendedDynamicState3ColorBlendEnable = VK_TRUE;
            eds3_feat.extendedDynamicState3ColorBlendEquation = VK_TRUE;
            eds3_feat.extendedDynamicState3ColorWriteMask = VK_TRUE;
            eds3_feat.extendedDynamicState3SampleMask = sm_ok ? VK_TRUE : VK_FALSE;
            eds3_feat.pNext = f2.pNext;
            f2.pNext = &eds3_feat;
            dev_exts.push_back(VK_EXT_EXTENDED_DYNAMIC_STATE_3_EXTENSION_NAME);
            caps_.eds3_fo_dynamic = true;
            caps_.eds3_sample_mask = sm_ok;
            if (has_device_extension(phys_, VK_EXT_EXTENDED_DYNAMIC_STATE_2_EXTENSION_NAME)) {
                VkPhysicalDeviceFeatures2 have2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &eds2_feat};
                vkGetPhysicalDeviceFeatures2(phys_, &have2);
                if (eds2_feat.extendedDynamicState2LogicOp == VK_TRUE) {
                    const VkBool32 base_eds2 = eds2_feat.extendedDynamicState2;
                    eds2_feat = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_2_FEATURES_EXT};
                    eds2_feat.extendedDynamicState2 = base_eds2;
                    eds2_feat.extendedDynamicState2LogicOp = VK_TRUE;
                    eds2_feat.pNext = f2.pNext;
                    f2.pNext = &eds2_feat;
                    dev_exts.push_back(VK_EXT_EXTENDED_DYNAMIC_STATE_2_EXTENSION_NAME);
                    caps_.eds2_logic_op = true;
                }
            }
        }
    }

    const os::Fd card_lock = memory::open_card_lock(phys_);
    // Submitter's card-lease timeline signals only on queue_ (queues_[0]); clamp to a single queue when leased.
    if (card_lock != os::kNoFd) {
        vk_queue_count_ = 1u;
        compute_family_ = UINT32_MAX;
    }
    const uint32_t base_universal_q = dedicated_compute() ? 1u : vk_queue_count_;
    const bool want_transfer_q = (card_lock < 0) && dedicated_transfer();
    // Pick a dedicated present+copy VkQueue owned exclusively by `gfx_present` (prefer `family_` first).
    present_family_ = UINT32_MAX;
    present_family_has_graphics_ = false;
    uint32_t present_queue_index = 0;
    {
        uint32_t nf = 0;
        vkGetPhysicalDeviceQueueFamilyProperties(phys_, &nf, nullptr);
        std::vector<VkQueueFamilyProperties> qf(nf);
        vkGetPhysicalDeviceQueueFamilyProperties(phys_, &nf, qf.data());
        for (uint32_t pass = 0; pass <= nf && present_family_ == UINT32_MAX; ++pass) {
            const uint32_t fi = (pass == 0) ? family_ : (pass - 1u);
            if (fi >= nf || (pass > 0 && fi == family_))
                continue;
            if ((qf[fi].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT)) == 0)
                continue;
            if (surface_) {
                VkBool32 sup = VK_FALSE;
                vkGetPhysicalDeviceSurfaceSupportKHR(phys_, fi, surface_, &sup);
                if (!sup)
                    continue;
            }
            const uint32_t used = (fi == family_)                                  ? base_universal_q
                                  : (dedicated_compute() && fi == compute_family_) ? (vk_queue_count_ - 1u)
                                  : (want_transfer_q && fi == transfer_family_)    ? 1u
                                                                                   : 0u;
            if (qf[fi].queueCount > used) {
                present_family_ = fi;
                present_family_has_graphics_ = (qf[fi].queueFlags & VK_QUEUE_GRAPHICS_BIT) != 0;
                present_queue_index = used;
            }
        }
    }
    if (present_family_ == UINT32_MAX) {
        if (card_lock != os::kNoFd)
            os::close(card_lock);
        DIAG(gpu_init_failed, "type=present_queue");
        return false;
    }
    const uint32_t universal_used_before_mem = base_universal_q + (present_family_ == family_ ? 1u : 0u);
    // In single-queue mode (`vk_queue_count_ == 1`, e.g. Windows WDDM default or NVPerf range mode) do not create an
    // unused second universal VkQueue for `mem_queue_`; leave `mem_queue_ = VK_NULL_HANDLE` so `Submitter` routes
    // rare GpuMemory copy-backs FIFO through `queue_` (`q0`) without extra hardware queue overhead or deadlock risk.
    const bool want_universal_mem_q = !want_transfer_q && (card_lock == os::kNoFd) && (vk_queue_count_ > 1u) &&
                                      (family_queue_count_ > universal_used_before_mem);
    float prio[kMaxQueues + 2] = {1.0f, 1.0f, 1.0f, 1.0f, 1.0f, 1.0f, 1.0f};
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family_;
    qci.queueCount = universal_used_before_mem + (want_universal_mem_q ? 1u : 0u);
    qci.pQueuePriorities = prio;
    VkDeviceCreateInfo dci2{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci2.pNext = &f2;
    VkDeviceQueueCreateInfo families[4] = {qci, qci, qci, qci};
    uint32_t fam_count = 1;
    if (dedicated_compute()) {
        families[fam_count].queueCount = (vk_queue_count_ - 1u) + (present_family_ == compute_family_ ? 1u : 0u);
        families[fam_count].queueFamilyIndex = compute_family_;
        ++fam_count;
    }
    if (want_transfer_q) {
        families[fam_count].queueCount = 1u + (present_family_ == transfer_family_ ? 1u : 0u);
        families[fam_count].queueFamilyIndex = transfer_family_;
        ++fam_count;
    }
    if (present_family_ != family_ && (!dedicated_compute() || present_family_ != compute_family_) &&
        (!want_transfer_q || present_family_ != transfer_family_)) {
        families[fam_count].queueCount = 1u;
        families[fam_count].queueFamilyIndex = present_family_;
        ++fam_count;
    }
    // 3. VK_KHR_global_priority / VK_EXT_global_priority: request HIGH queue priority when the driver advertises it;
    // falls back cleanly to MEDIUM if the kernel/process lacks privilege (VK_ERROR_NOT_PERMITTED_KHR).
    caps_.high_global_priority = false;
    VkDeviceQueueGlobalPriorityCreateInfoKHR q_global_prio[4]{};
    const char* gp_ext = nullptr;
    if (has_device_extension(phys_, VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME))
        gp_ext = VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME;
    else if (has_device_extension(phys_, VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME))
        gp_ext = VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME;
    bool try_high_prio = false;
    if (gp_ext) {
        uint32_t nf = 0;
        vkGetPhysicalDeviceQueueFamilyProperties2(phys_, &nf, nullptr);
        std::vector<VkQueueFamilyGlobalPriorityPropertiesKHR> gpp(
            nf,
            VkQueueFamilyGlobalPriorityPropertiesKHR{VK_STRUCTURE_TYPE_QUEUE_FAMILY_GLOBAL_PRIORITY_PROPERTIES_KHR});
        std::vector<VkQueueFamilyProperties2> qfp2(
            nf, VkQueueFamilyProperties2{VK_STRUCTURE_TYPE_QUEUE_FAMILY_PROPERTIES_2});
        for (uint32_t k = 0; k < nf; ++k)
            qfp2[k].pNext = &gpp[k];
        vkGetPhysicalDeviceQueueFamilyProperties2(phys_, &nf, qfp2.data());
        auto family_has_high = [&](uint32_t fi) -> bool {
            if (fi >= nf)
                return false;
            for (uint32_t k = 0; k < gpp[fi].priorityCount && k < VK_MAX_GLOBAL_PRIORITY_SIZE_KHR; ++k)
                if (gpp[fi].priorities[k] == VK_QUEUE_GLOBAL_PRIORITY_HIGH_KHR)
                    return true;
            return false;
        };
        try_high_prio = true;
        for (uint32_t k = 0; k < fam_count; ++k)
            if (!family_has_high(families[k].queueFamilyIndex))
                try_high_prio = false;
        if (try_high_prio) {
            dev_exts.push_back(gp_ext);
            for (uint32_t k = 0; k < fam_count; ++k) {
                q_global_prio[k] = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_GLOBAL_PRIORITY_CREATE_INFO_KHR};
                q_global_prio[k].globalPriority = VK_QUEUE_GLOBAL_PRIORITY_HIGH_KHR;
                families[k].pNext = &q_global_prio[k];
            }
        }
    }
    dci2.queueCreateInfoCount = fam_count;
    dci2.pQueueCreateInfos = families;
    dci2.enabledExtensionCount = uint32_t(dev_exts.size());
    dci2.ppEnabledExtensionNames = dev_exts.data();
    VkResult create_r = vkCreateDevice(phys_, &dci2, nullptr, &device_);
    if (create_r == VK_ERROR_NOT_PERMITTED_KHR && try_high_prio) {
        for (uint32_t k = 0; k < fam_count; ++k)
            families[k].pNext = nullptr;
        try_high_prio = false;
        create_r = vkCreateDevice(phys_, &dci2, nullptr, &device_);
    }
    if (create_r == VK_ERROR_INITIALIZATION_FAILED && !ngx_dev_exts_storage.empty()) {
        // vkd3d-proton / DXVK fallback: if NVX/CUDA binary-import initialization fails (e.g. sandboxed/constrained
        // VA space), strip VK_NVX_* extensions and retry so the game still boots without DLSS.
        std::vector<const char*> filtered;
        filtered.reserve(dev_exts.size());
        for (const char* e : dev_exts) {
            if (e && std::strncmp(e, "VK_NVX_", 7) != 0)
                filtered.push_back(e);
        }
        if (filtered.size() < dev_exts.size()) {
            dev_exts = std::move(filtered);
            dci2.enabledExtensionCount = uint32_t(dev_exts.size());
            dci2.ppEnabledExtensionNames = dev_exts.data();
            DIAG(gpu_dlss_failed, "type=device_create_nvx_fallback code=%d", int(create_r));
            create_r = vkCreateDevice(phys_, &dci2, nullptr, &device_);
        }
    }
    if (create_r != VK_SUCCESS) {
        if (card_lock != os::kNoFd)
            os::close(card_lock);
        DIAG(gpu_vk_error, "operation=vkCreateDevice code=%d", int(create_r));
        device_ = VK_NULL_HANDLE;
        return false;
    }
    caps_.high_global_priority = try_high_prio;
    for (uint32_t q = 0; q < vk_queue_count_; ++q)
        vkGetDeviceQueue(device_, family_for_queue(q), dedicated_compute() && q ? q - 1 : q, &queues_[q]);
    queue_ = queues_[0];
    vkGetDeviceQueue(device_, present_family_, present_queue_index, &present_vk_queue_);
    mem_queue_ = VK_NULL_HANDLE;
    if (want_transfer_q)
        vkGetDeviceQueue(device_, transfer_family_, 0, &mem_queue_);
    else if (want_universal_mem_q)
        vkGetDeviceQueue(device_, family_, universal_used_before_mem, &mem_queue_);
    else
        transfer_family_ = UINT32_MAX;
    submitter_.set_busy_hook([](void* p) noexcept { static_cast<ImageReaper*>(p)->begin_submit_critical(); },
                             [](void* p) noexcept { static_cast<ImageReaper*>(p)->end_submit_critical(); },
                             &image_reaper_);
    submitter_.start(queue_, device_, card_lock, [this](const char* op) { stop_device_lost(op); });
    present_->swapchain_maint.init(device_, swapchain_maint_ok);
    // Reflex is NVIDIA's (VK_NV_low_latency2): asked of another card it only warns that it is missing.
    low_latency_.init(device_, phys_props_.vendorID == 0x10de ? config_.display.low_latency : LowLatencyMode::Off,
                      low_latency_ext);
    procs_.set_hdr_metadata =
        present_->hdr_metadata_ext
            ? reinterpret_cast<PFN_vkSetHdrMetadataEXT>(vkGetDeviceProcAddr(device_, "vkSetHdrMetadataEXT"))
            : nullptr;
    procs_.cmd_copy_memory_indirect_khr = copy_indirect_khr
                                              ? reinterpret_cast<PFN_vkCmdCopyMemoryIndirectKHR>(
                                                    vkGetDeviceProcAddr(device_, "vkCmdCopyMemoryIndirectKHR"))
                                              : nullptr;
    procs_.cmd_copy_memory_indirect_nv =
        copy_indirect_nv
            ? reinterpret_cast<PFN_vkCmdCopyMemoryIndirectNV>(vkGetDeviceProcAddr(device_, "vkCmdCopyMemoryIndirectNV"))
            : nullptr;
    procs_.cmd_push_data = reinterpret_cast<PFN_vkCmdPushDataEXT>(vkGetDeviceProcAddr(device_, "vkCmdPushDataEXT"));
    procs_.calibrated_timestamps =
        profile_.calibrated_timestamps
            ? reinterpret_cast<PFN_vkGetCalibratedTimestampsKHR>(vkGetDeviceProcAddr(
                  device_, has_cal_khr ? "vkGetCalibratedTimestampsKHR" : "vkGetCalibratedTimestampsEXT"))
            : nullptr;
    if (buffer_marker)
        procs_.cmd_write_buffer_marker = reinterpret_cast<PFN_vkCmdWriteBufferMarker2AMD>(
            vkGetDeviceProcAddr(device_, "vkCmdWriteBufferMarker2AMD"));
    if (caps_.depth_bias_exact)
        procs_.cmd_set_depth_bias2 =
            reinterpret_cast<PFN_vkCmdSetDepthBias2EXT>(vkGetDeviceProcAddr(device_, "vkCmdSetDepthBias2EXT"));
    if (vrs)
        procs_.cmd_set_fragment_shading_rate = reinterpret_cast<PFN_vkCmdSetFragmentShadingRateKHR>(
            vkGetDeviceProcAddr(device_, "vkCmdSetFragmentShadingRateKHR"));
    if (device_fault_ext)
        procs_.get_device_fault_info =
            reinterpret_cast<PFN_vkGetDeviceFaultInfoEXT>(vkGetDeviceProcAddr(device_, "vkGetDeviceFaultInfoEXT"));
    if (nv_checkpoints_ext) {
        procs_.cmd_set_checkpoint_nv =
            reinterpret_cast<PFN_vkCmdSetCheckpointNV>(vkGetDeviceProcAddr(device_, "vkCmdSetCheckpointNV"));
        procs_.get_queue_checkpoint_data_nv = reinterpret_cast<PFN_vkGetQueueCheckpointDataNV>(
            vkGetDeviceProcAddr(device_, "vkGetQueueCheckpointDataNV"));
    }
    if (caps_.pipeline_binary) {
        procs_.create_pipeline_binaries = reinterpret_cast<PFN_vkCreatePipelineBinariesKHR>(
            vkGetDeviceProcAddr(device_, "vkCreatePipelineBinariesKHR"));
        procs_.destroy_pipeline_binary = reinterpret_cast<PFN_vkDestroyPipelineBinaryKHR>(
            vkGetDeviceProcAddr(device_, "vkDestroyPipelineBinaryKHR"));
        procs_.get_pipeline_binary_data = reinterpret_cast<PFN_vkGetPipelineBinaryDataKHR>(
            vkGetDeviceProcAddr(device_, "vkGetPipelineBinaryDataKHR"));
        procs_.get_pipeline_key =
            reinterpret_cast<PFN_vkGetPipelineKeyKHR>(vkGetDeviceProcAddr(device_, "vkGetPipelineKeyKHR"));
        procs_.release_captured_pipeline_data = reinterpret_cast<PFN_vkReleaseCapturedPipelineDataKHR>(
            vkGetDeviceProcAddr(device_, "vkReleaseCapturedPipelineDataKHR"));
        if (!procs_.create_pipeline_binaries || !procs_.destroy_pipeline_binary || !procs_.get_pipeline_binary_data ||
            !procs_.get_pipeline_key || !procs_.release_captured_pipeline_data)
            caps_.pipeline_binary = false;
    }
    if (caps_.eds3_fo_dynamic) {
        procs_.cmd_set_color_blend_enable = reinterpret_cast<PFN_vkCmdSetColorBlendEnableEXT>(
            vkGetDeviceProcAddr(device_, "vkCmdSetColorBlendEnableEXT"));
        procs_.cmd_set_color_blend_equation = reinterpret_cast<PFN_vkCmdSetColorBlendEquationEXT>(
            vkGetDeviceProcAddr(device_, "vkCmdSetColorBlendEquationEXT"));
        procs_.cmd_set_color_write_mask =
            reinterpret_cast<PFN_vkCmdSetColorWriteMaskEXT>(vkGetDeviceProcAddr(device_, "vkCmdSetColorWriteMaskEXT"));
        procs_.cmd_set_alpha_to_coverage_enable = reinterpret_cast<PFN_vkCmdSetAlphaToCoverageEnableEXT>(
            vkGetDeviceProcAddr(device_, "vkCmdSetAlphaToCoverageEnableEXT"));
        procs_.cmd_set_logic_op_enable =
            reinterpret_cast<PFN_vkCmdSetLogicOpEnableEXT>(vkGetDeviceProcAddr(device_, "vkCmdSetLogicOpEnableEXT"));
        if (!procs_.cmd_set_color_blend_enable || !procs_.cmd_set_color_blend_equation ||
            !procs_.cmd_set_color_write_mask || !procs_.cmd_set_alpha_to_coverage_enable ||
            !procs_.cmd_set_logic_op_enable) {
            caps_.eds3_fo_dynamic = false;
            caps_.eds3_sample_mask = false;
            caps_.eds2_logic_op = false;
        } else {
            if (caps_.eds3_sample_mask) {
                procs_.cmd_set_sample_mask =
                    reinterpret_cast<PFN_vkCmdSetSampleMaskEXT>(vkGetDeviceProcAddr(device_, "vkCmdSetSampleMaskEXT"));
                if (!procs_.cmd_set_sample_mask)
                    caps_.eds3_sample_mask = false;
            }
            if (caps_.eds2_logic_op) {
                procs_.cmd_set_logic_op =
                    reinterpret_cast<PFN_vkCmdSetLogicOpEXT>(vkGetDeviceProcAddr(device_, "vkCmdSetLogicOpEXT"));
                if (!procs_.cmd_set_logic_op)
                    caps_.eds2_logic_op = false;
            }
        }
    }
    return true;
}

} // namespace host::gfx
