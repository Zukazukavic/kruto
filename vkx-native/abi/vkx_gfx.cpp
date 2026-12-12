// The C ABI's device part (0.3, 0.4): the translation provider registered, host::gfx started, stopped and described,
// and the ahead-of-time compute build; 0.21 the prebuild's fill of the pipeline store (host/app/shipped_fill.cpp).
#include "vkx.h"
#include "vkx_host.h"
#include "vkx_hud.h"
#include "vkx_start_diag.h"

#include "gfx/memory/card_lock.h"
#include "gfx/memory/heavy_compile_lock.h"
#include "gfx/d3d12_xs.h"
#include "gfx/desc/pipeline_desc.h"
#include "gfx/desc/root_signature.h"
#include "gfx/ngx_dlss.h"
#include "gfx/vk_backend.h"
#include "mem/xmem.h"
#include "gfx/pipeline_capture.h"
#include "runlog.h"
#include "shipped.h"
#include "shipped_fill.h"
#include "translation.h"

#include <SDL3/SDL.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstddef>
#include <cstring>
#include <filesystem>
#include <map>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace {
std::mutex g_mu;
std::string g_translator_line;
void* g_com_device = nullptr; // the device vkx_prebuild_compute builds through, made on first use
bool g_prebuild = false;      // started with VkxStartConfig::prebuild

void put_why(char* why, uint64_t len, const std::string& text) {
    if (!why || len == 0)
        return;
    const size_t n = std::min<size_t>(text.size(), len - 1);
    std::memcpy(why, text.data(), n);
    why[n] = 0;
}

// The shared port's prebuild (app/src/prebuild.cpp create_device): the device as the title creates it.
void* com_device() {
    if (!g_com_device) {
        host::gfx::D3D12XboxCreateDeviceParams params{};
        params.version = 0x20004u;
        params.ring_buffer_bytes = 0x100000u;
        host::gfx::host_D3D12XboxCreateDevice(nullptr, &params, nullptr, &g_com_device);
    }
    return g_com_device;
}

} // namespace

// ---------------------------------------------------------------- the window's input (0.10)
namespace {
void (*g_on_event)(const VkxWindowEvent*) = nullptr;
void (*g_on_close)() = nullptr;
std::atomic<std::thread::id> g_window_thread{};
// The title may read its window messages on another thread than the one that started vkx (the game's
// device thread never reads them): the first other thread that pumps takes the window's events, once.
std::atomic<bool> g_window_thread_moved{false};
std::atomic<int32_t> g_relative_request{-1}; // -1 none, else the mode asked for

void window_size(SDL_Window* w, VkxWindowEvent& e) {
    int pw = 0, ph = 0;
    if (w && SDL_GetWindowSizeInPixels(w, &pw, &ph)) {
        e.window_width = uint32_t(pw);
        e.window_height = uint32_t(ph);
    }
}

// SDL's events as vkx's (pointer positions from window coordinates to pixels).
void window_event(const SDL_Event* ev) {
    if (!g_on_event || !ev)
        return;
    VkxWindowEvent e{};
    SDL_Window* w = SDL_GetWindowFromID(ev->window.windowID);
    const float density = w ? SDL_GetWindowPixelDensity(w) : 1.f;
    const float scale = density > 0.f ? density : 1.f;
    switch (ev->type) {
    case SDL_EVENT_KEY_DOWN:
    case SDL_EVENT_KEY_UP:
        e.kind = VKX_EVENT_KEY;
        e.down = ev->type == SDL_EVENT_KEY_DOWN;
        e.code = uint32_t(ev->key.scancode);
        e.repeat = ev->key.repeat;
        break;
    case SDL_EVENT_MOUSE_BUTTON_DOWN:
    case SDL_EVENT_MOUSE_BUTTON_UP:
        e.kind = VKX_EVENT_BUTTON;
        e.down = ev->type == SDL_EVENT_MOUSE_BUTTON_DOWN;
        e.code = ev->button.button;
        e.x = ev->button.x * scale;
        e.y = ev->button.y * scale;
        break;
    case SDL_EVENT_MOUSE_MOTION:
        e.kind = VKX_EVENT_MOTION;
        e.x = ev->motion.x * scale;
        e.y = ev->motion.y * scale;
        e.dx = ev->motion.xrel;
        e.dy = ev->motion.yrel;
        break;
    case SDL_EVENT_MOUSE_WHEEL: {
        e.kind = VKX_EVENT_WHEEL;
        const float flip = ev->wheel.direction == SDL_MOUSEWHEEL_FLIPPED ? -1.f : 1.f;
        e.x = ev->wheel.mouse_x * scale;
        e.y = ev->wheel.mouse_y * scale;
        e.dx = ev->wheel.x * flip;
        e.dy = ev->wheel.y * flip;
        e.whole = ev->wheel.integer_y != 0 && float(ev->wheel.integer_y) == ev->wheel.y;
        break;
    }
    case SDL_EVENT_WINDOW_FOCUS_GAINED:
    case SDL_EVENT_WINDOW_FOCUS_LOST:
        e.kind = VKX_EVENT_FOCUS;
        e.down = ev->type == SDL_EVENT_WINDOW_FOCUS_GAINED;
        break;
    case SDL_EVENT_WINDOW_MOUSE_ENTER:
    case SDL_EVENT_WINDOW_MOUSE_LEAVE:
        e.kind = VKX_EVENT_POINTER;
        e.down = ev->type == SDL_EVENT_WINDOW_MOUSE_ENTER;
        break;
    default:
        return;
    }
    window_size(w, e);
    g_on_event(&e);
}

void window_close() {
    if (g_on_close)
        g_on_close();
}

// On the pumping thread, after the events: the relative mouse mode the host asked for.
void after_window_events(SDL_Window* w) {
    const int32_t want = g_relative_request.exchange(-1);
    if (want < 0 || !w)
        return;
    SDL_SetWindowRelativeMouseMode(w, want != 0);
    if (g_on_event) {
        VkxWindowEvent e{};
        e.kind = VKX_EVENT_RELATIVE;
        e.down = SDL_GetWindowRelativeMouseMode(w) ? 1 : 0;
        window_size(w, e);
        g_on_event(&e);
    }
}

// From the presenting thread: where the content is shown in the window (normalised; pointer events carry the
// window's pixel size).
void present_viewport(uint32_t src_w, uint32_t src_h, float x0, float y0, float vw, float vh) {
    if (!g_on_event)
        return;
    VkxWindowEvent e{};
    e.kind = VKX_EVENT_VIEWPORT;
    e.width = src_w;
    e.height = src_h;
    e.x = x0;
    e.y = y0;
    e.dx = vw;
    e.dy = vh;
    g_on_event(&e);
}
} // namespace

extern "C" int32_t vkx_window_pump(int32_t wait_ms) {
    auto* d = host::gfx::started() ? host::gfx::active_device() : nullptr;
    if (!d)
        return -1;
    const std::thread::id me = std::this_thread::get_id();
    if (g_window_thread.load() != me) {
        if (g_window_thread_moved.exchange(true))
            return 0;
        g_window_thread = me;
        host::app::runlog_line(false, "vkx: the window's events are pumped on the thread that reads the title's "
                                      "window messages (not the one that started vkx)");
    }
    d->pump_window_events(wait_ms > 0 ? wait_ms : 0);
    return 1;
}

extern "C" int32_t vkx_window_set_relative_mouse(int32_t on) {
    if (!host::gfx::started())
        return -1;
    g_relative_request = on ? 1 : 0;
    return 0;
}

extern "C" int32_t vkx_display_hdr(VkxDisplayHdr* out) {
    if (!out || out->struct_size < sizeof(VkxDisplayHdr))
        return -1;
    auto* d = host::gfx::started() ? host::gfx::active_device() : nullptr;
    if (!d)
        return -1;
    const host::gfx::DisplayHdrState st = d->display_hdr_state();
    out->supported = st.supported ? 1 : 0;
    out->min_nits = st.min_nits;
    out->max_nits = st.max_nits;
    out->max_full_frame_nits = st.max_full_frame_nits;
    out->paper_white_nits = st.paper_white_nits;
    return 0;
}

extern "C" int32_t vkx_start(const VkxStartConfig* config) {
    constexpr size_t kV03 = offsetof(VkxStartConfig, shader_override_dir);
    if (!config || config->struct_size < kV03 || config->window_mode > VKX_WINDOW_HEADLESS)
        return -1;
    if (!vkx::host() || !host::mem::initialized())
        return -2;
    std::lock_guard lk(g_mu);
    if (host::gfx::started())
        return 0;
    const char* overrides =
        config->struct_size >= offsetof(VkxStartConfig, shader_override_dir) + sizeof(config->shader_override_dir)
            ? config->shader_override_dir
            : nullptr;
    // The provider first, as the shared port's main does: the graphics layer keys its pipeline store on its version.
    host::gfx::GfxRuntimeConfig cfg;
    host::app::TranslatorConfig tc;
    vkx::apply_start_diagnostics(*config, cfg.vk, tc);
    tc.shader_override_dir = overrides && overrides[0] ? overrides : "";
    g_translator_line = host::app::register_translation_provider(tc);
    host::app::runlog_line(false, "%s", g_translator_line.c_str());
    cfg.vk.window_mode = static_cast<host::gfx::WindowMode>(config->window_mode);
    cfg.vk.width = config->width ? config->width : 1280;
    cfg.vk.height = config->height ? config->height : 720;
    cfg.vk.window_title = config->window_title && config->window_title[0] ? config->window_title : "vkx";
    cfg.vk.enable_validation = config->validation != 0;
    cfg.vk.read_standalone_env = config->read_env != 0;
    cfg.pipeline_cache_path =
        config->pipeline_cache_path && config->pipeline_cache_path[0] ? config->pipeline_cache_path : "-";
    if (!config->read_env) {
        // A host that reads no environment configures the process-wide locks itself (gfx/memory/README.md). The
        // Radeon lock is the shared port's, for test suites sharing one card: off, or it cuts a run to one queue.
        host::gfx::memory::set_card_lock_off();
        // The heavy compile lock beside the pipeline store (the run's own, claimed with the run's lock): without a
        // path it stops the process at the first module of 750,000 words, which RADV reaches before NVIDIA does.
        // Such a compile may take minutes there, so the deadline is long.
        if (config->pipeline_cache_path && config->pipeline_cache_path[0]) {
            const std::filesystem::path lock = std::filesystem::path(config->pipeline_cache_path).parent_path() / "heavy.lock";
            bool existed = false;
            int err = 0;
            const host::os::Fd fd =
                host::os::open_file(lock, host::os::OpenMode::read_write, host::os::OpenDisp::open_always, existed, err);
            if (fd != host::os::kNoFd) {
                host::os::close(fd);
                host::gfx::memory::HeavyCompileLockConfig hc;
                hc.lock_path = lock.string();
                hc.front = false;
                hc.limit_s = 600;
                host::gfx::memory::HeavyCompileLock::configure(std::move(hc));
            }
        }
    }
    cfg.set_event = config->set_event;
    if (config->struct_size >= offsetof(VkxStartConfig, on_window_event)) {
        if (config->dlss_feature_dir && config->dlss_feature_dir[0])
            cfg.vk.dlss_feature_dir = config->dlss_feature_dir;
        if (config->dlss_data_dir && config->dlss_data_dir[0])
            cfg.vk.dlss_data_dir = config->dlss_data_dir;
    }
    constexpr size_t kV010 = offsetof(VkxStartConfig, on_window_close) + sizeof(config->on_window_close);
    if (config->struct_size >= kV010) {
        g_on_event = config->on_window_event;
        g_on_close = config->on_window_close;
        if (g_on_event) {
            cfg.vk.on_window_event = &window_event;
            cfg.vk.on_present_viewport = &present_viewport;
            cfg.vk.diag_hotkeys = false;
        }
        cfg.vk.on_window_close = g_on_close ? &window_close : nullptr;
        cfg.vk.after_window_events = &after_window_events;
    }
    if (config->struct_size >= offsetof(VkxStartConfig, cursor) + sizeof(config->cursor))
        cfg.vk.cursor_policy = config->cursor <= 2 ? int(config->cursor) : 0;
    if (config->struct_size >= offsetof(VkxStartConfig, dlss_nr_dll) + sizeof(config->dlss_nr_dll)) {
        if (config->device_name && config->device_name[0])
            cfg.vk.device.name = config->device_name;
        cfg.vk.display.fullscreen = config->fullscreen != 0;
        cfg.vk.dlss_sr_mode = static_cast<host::gfx::DlssSrMode>(std::min<uint32_t>(config->dlss_sr, 5));
        cfg.vk.dlss_fg_mode = static_cast<host::gfx::DlssFgMode>(std::min<uint32_t>(config->dlss_fg, 5));
        cfg.vk.dlss_rr = config->dlss_rr != 0;
        cfg.vk.dlss_nr = config->dlss_nr != 0;
        cfg.vk.dlss_render_preset = config->dlss_preset;
        if (config->dlss_nr_dll && config->dlss_nr_dll[0])
            cfg.vk.dlss_nr_dll_path = config->dlss_nr_dll;
    }
    // The performance HUD: F9 on the window steps it whatever it starts at (a 0.18 caller: off).
    if (config->struct_size >= offsetof(VkxStartConfig, compile_notice) + sizeof(config->compile_notice))
        vkx::hud_configure(config->hud_level, config->hud_corner, config->compile_notice != 2);
    else
        vkx::hud_configure(VKX_HUD_OFF, VKX_HUD_TOP_LEFT, true);
    cfg.vk.on_hud_toggle_hotkey = &vkx::hud_next_level;
    if (config->struct_size >= offsetof(VkxStartConfig, pipeline_capture_tag) + sizeof(config->pipeline_capture_tag)) {
        // A prebuild's device only builds into the store: the used pipelines are not restored (the shared port's
        // main sets prewarm_used_pipelines = !is_prebuild).
        cfg.prewarm_used_pipelines = config->prebuild == 0;
        g_prebuild = config->prebuild != 0;
        if (config->pipeline_capture_path && config->pipeline_capture_path[0] && config->pipeline_capture_tag &&
            config->pipeline_capture_tag[0]) {
            cfg.pipeline_capture_path = config->pipeline_capture_path;
            cfg.pipeline_capture_tag = config->pipeline_capture_tag;
        }
    }
    if (config->struct_size >= offsetof(VkxStartConfig, window_icon_png) + sizeof(config->window_icon_png) &&
        config->window_icon_png && config->window_icon_png[0])
        cfg.vk.window_icon_path = config->window_icon_png;
    if (config->struct_size >= offsetof(VkxStartConfig, capture_watch) + sizeof(config->capture_watch) &&
        config->capture_dir && config->capture_dir[0]) {
        host::gfx::FrameCaptureConfig& fc = cfg.vk.capture;
        fc.dir = config->capture_dir;
        fc.frame_spec.clear(); // nothing until F7
        fc.raw_mode = 2;       // stats and previews, no raw dumps
        if (config->capture_watch && config->capture_watch[0]) {
            unsigned ww = 0, wh = 0, wx = 0, wy = 0, wr = 8;
            if (std::sscanf(config->capture_watch, "%ux%u:%u,%u:%u", &ww, &wh, &wx, &wy, &wr) >= 4 && ww && wh &&
                wx < ww && wy < wh) {
                fc.watch_w = ww;
                fc.watch_h = wh;
                fc.watch_x = wx;
                fc.watch_y = wy;
                fc.watch_radius = std::min(wr, 64u);
                fc.watch_draws = true;
            }
        }
        cfg.vk.capture_hotkey = true;
    }
    if (config->struct_size >= offsetof(VkxStartConfig, output_name) + sizeof(config->output_name) &&
        config->output_name && config->output_name[0]) {
        cfg.vk.output_name = config->output_name;
        cfg.vk.display.fullscreen = true;
    }
    if (config->struct_size >= offsetof(VkxStartConfig, hdr_mode) + sizeof(config->hdr_mode))
        cfg.vk.display.hdr_mode = config->hdr_mode == VKX_HDR_ON    ? host::gfx::HdrMode::On
                                  : config->hdr_mode == VKX_HDR_OFF ? host::gfx::HdrMode::Off
                                                                    : host::gfx::HdrMode::Auto;
    g_window_thread = std::this_thread::get_id(); // SDL's window and its events belong to this thread
    g_window_thread_moved = false;
    cfg.translator_version = host::app::translation_provider_version();
    cfg.base_translator_version = host::app::translation_base_provider_version();
    host::app::apply_translation_overrides(cfg.vk.diag);
    if (!host::gfx::start(cfg))
        return -3;
    if (auto* dev = host::gfx::active_device())
        vkx::hud_attach(*dev);
    vkx_hooks_wire_sink(); // the observation hooks' events go to the new device's GPU memory side
    return 0;
}

extern "C" int32_t vkx_started(void) {
    return host::gfx::started() ? 1 : 0;
}

extern "C" void vkx_stop(void) {
    std::lock_guard lk(g_mu);
    g_prebuild = false;
    if (g_com_device) {
        // The device's last release saves the pipeline cache (the shared prebuild's release_and_save).
        using Release = uint32_t(__attribute__((ms_abi))*)(void*);
        reinterpret_cast<Release>((*static_cast<void***>(g_com_device))[2])(g_com_device);
        g_com_device = nullptr;
    }
    host::gfx::stop();
}

extern "C" int32_t vkx_device_info(VkxDeviceInfo* out) {
    if (!out || out->struct_size < sizeof(VkxDeviceInfo))
        return -1;
    const host::gfx::VkDeviceContext* dev = host::gfx::active_device();
    if (!host::gfx::started() || !dev)
        return -1;
    VkPhysicalDeviceProperties p{};
    vkGetPhysicalDeviceProperties(dev->physical_device(), &p);
    out->vendor_id = p.vendorID;
    out->device_id = p.deviceID;
    out->api_version = p.apiVersion;
    const auto mode = dev->config().window_mode;
    out->window_mode = mode == host::gfx::WindowMode::Auto ? VKX_WINDOW_VISIBLE : static_cast<uint32_t>(mode);
    out->native_ray_tracing = dev->supports_native_rt() ? 1 : 0;
    std::memset(out->device_name, 0, sizeof out->device_name);
    std::strncpy(out->device_name, p.deviceName, sizeof out->device_name - 1);
#if defined(HOST_GFX_HAVE_NGX_DLSS) && HOST_GFX_HAVE_NGX_DLSS
    out->ngx_sdk = 1;
#else
    out->ngx_sdk = 0;
#endif
    // Asked once per device: no NGX init, no feature (NgxDlss::query_feature_support).
    static uint32_t s_ngx[3] = {~0u, ~0u, ~0u};
    static const void* s_for = nullptr;
    if (s_for != dev) {
        std::string why;
        if (!host::gfx::NgxDlss::query_feature_support(dev->instance(), dev->physical_device(),
                                                       dev->config().dlss_feature_dir, dev->config().dlss_data_dir,
                                                       s_ngx[0], s_ngx[1], s_ngx[2], &why) &&
            !why.empty())
            host::app::runlog_line(false, "[dlss] NGX feature support not known: %s", why.c_str());
        s_for = dev;
    }
    out->ngx_sr = s_ngx[0];
    out->ngx_fg = s_ngx[1];
    out->ngx_rr = s_ngx[2];
    // Asked of the driver directly (the direct frame arena note, phase 4): the extension, then its feature.
    uint32_t n = 0;
    vkEnumerateDeviceExtensionProperties(dev->physical_device(), nullptr, &n, nullptr);
    std::vector<VkExtensionProperties> exts(n);
    vkEnumerateDeviceExtensionProperties(dev->physical_device(), nullptr, &n, exts.data());
    out->map_memory_placed_ext = 0;
    for (const VkExtensionProperties& e : exts)
        if (std::strcmp(e.extensionName, VK_EXT_MAP_MEMORY_PLACED_EXTENSION_NAME) == 0)
            out->map_memory_placed_ext = 1;
    VkPhysicalDeviceMapMemoryPlacedFeaturesEXT placed{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAP_MEMORY_PLACED_FEATURES_EXT};
    VkPhysicalDeviceFeatures2 f2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2};
    f2.pNext = &placed;
    if (out->map_memory_placed_ext)
        vkGetPhysicalDeviceFeatures2(dev->physical_device(), &f2);
    out->map_memory_placed = placed.memoryMapPlaced ? 1 : 0;
    // gpu_memory() is not const; the query only reads.
    auto* d = const_cast<host::gfx::VkDeviceContext*>(dev);
    out->direct_frame_arena = d->gpu_memory().can_use_direct_frame_arena() ? 1 : 0;
    return 0;
}

extern "C" const char* vkx_translator_line(void) {
    return host::gfx::started() ? g_translator_line.c_str() : nullptr;
}

extern "C" int32_t vkx_dlss_probe(uint32_t width, uint32_t height, VkxDlssStatus* out) {
    if (!out || out->struct_size < sizeof(VkxDlssStatus))
        return -1;
    host::gfx::VkDeviceContext* dev = host::gfx::active_device();
    if (!host::gfx::started() || !dev)
        return -1;
    out->active_mask = (dev->dlss_sr_active() ? 1u : 0u) | (dev->dlss_fg_active() ? 2u : 0u) |
                       (dev->dlss_rr_active() ? 4u : 0u) | (dev->dlss_nr_active() ? 8u : 0u);
    out->fg_multi_frame_count = dev->dlss_fg_multi_frame_count();
    std::string why;
    uint32_t created = 0;
    dev->dlss_probe_features(width, height, created, why);
    out->created_mask = created;
    // What did not start: the settings asked for it, the device has it off.
    const auto& c = dev->config();
    if (c.dlss_sr_mode != host::gfx::DlssSrMode::Off && !dev->dlss_sr_active())
        why = "SR did not start (see [dlss] lines); " + why;
    if (c.dlss_fg_mode != host::gfx::DlssFgMode::Off && !dev->dlss_fg_active())
        why = "FG did not start; " + why;
    if (c.dlss_rr && !dev->dlss_rr_active())
        why = (dev->dlss_rr_available() ? "RR needs SR; " : "RR not available; ") + why;
    if (c.dlss_nr && !dev->dlss_nr_active())
        why = "NR did not start; " + why;
    std::memset(out->why, 0, sizeof out->why);
    std::strncpy(out->why, why.c_str(), sizeof out->why - 1);
    return 0;
}

extern "C" void vkx_pipeline_compiles(uint32_t* in_flight, uint64_t* finished) {
    if (in_flight)
        *in_flight = host::gfx::memory::compiles_in_flight.load(std::memory_order_relaxed);
    if (finished)
        *finished = host::gfx::memory::compiles_finished.load(std::memory_order_relaxed);
}

extern "C" int32_t vkx_prebuild_compute(const void* container, uint64_t size, char* why, uint64_t why_len) {
    std::lock_guard lk(g_mu);
    if (!host::gfx::started())
        return -1;
    void* dev = com_device();
    if (!dev) {
        put_why(why, why_len, "D3D12XboxCreateDevice gave no device");
        return 0;
    }
    std::string reason;
    host::gfx::D3D12ComputePipelineStateDesc d{};
    d.cs.shader_bytecode = container;
    d.cs.bytecode_length = size;
    host::gfx::ComputePipelineDesc cdesc;
    host::gfx::decode_compute_pipeline_desc(d, cdesc, 0);
    cdesc.raw_root_signature = host::app::program_root_signature(dev, container, size, reason);
    if (!cdesc.raw_root_signature) {
        put_why(why, why_len, reason);
        return 0;
    }
    const host::gfx::PrebuildResult r = host::gfx::prebuild_compute_pipeline(dev, cdesc, "vkx_prebuild_compute");
    if (!r.built) {
        std::string w = r.why;
        if (const std::string refusal = host::app::translation_refusal(cdesc.cs.hash_fnv1a); !refusal.empty())
            w += (w.empty() ? "" : "; ") + std::string("translator: ") + refusal;
        put_why(why, why_len, w);
        return 0;
    }
    put_why(why, why_len, "");
    return 1;
}

// ---------------------------------------------------------------- 0.21: the prebuild
// The shared port's run_prebuild_shipped (app/src/prebuild.cpp) without its worker processes, record file and gate: the
// shipped list read, the capture's state, fill_shipped on the device, counted as it goes.
extern "C" int32_t vkx_prebuild_shipped(const VkxPrebuildRequest* req, VkxPrebuildStatus* out) {
    if (!req || req->struct_size < sizeof(VkxPrebuildRequest) || !out || out->struct_size < sizeof(VkxPrebuildStatus))
        return -1;
    const uint32_t out_size = out->struct_size;
    std::memset(out, 0, sizeof(VkxPrebuildStatus));
    out->struct_size = out_size;
    std::lock_guard lk(g_mu);
    if (!host::gfx::started() || !g_prebuild) {
        put_why(out->why, sizeof out->why, !host::gfx::started() ? "the device is not started"
                                                                  : "the device was not started for a prebuild");
        return -1;
    }
    const auto t0 = std::chrono::steady_clock::now();
    const std::filesystem::path rpf = req->shaders_rpf ? req->shaders_rpf : "";
    const host::app::ShippedList L = host::app::read_shipped_list(rpf, host::app::package_shaders_archive());
    if (!L.bad.empty()) {
        put_why(out->why, sizeof out->why, L.bad);
        return -2;
    }
    out->stages = uint32_t(L.stages.size());
    host::app::CapturedState captured;
    if (req->capture_path && req->capture_path[0]) {
        host::gfx::PipelineCapture cap;
        std::string why;
        if (host::gfx::read_pipeline_capture(req->capture_path, req->capture_tag ? req->capture_tag : "", cap, why)) {
            captured = host::app::captured_state(cap);
            out->captured = uint32_t(captured.descriptions);
        }
    }
    void* dev = com_device();
    if (!dev) {
        put_why(out->why, sizeof out->why, "D3D12XboxCreateDevice gave no device");
        return -1;
    }
    const std::vector<uint32_t> which = host::app::slice_across_sizes(L, req->limit);
    out->asked = uint32_t(which.size());
    const unsigned cores = std::max(1u, std::thread::hardware_concurrency());
    host::app::FillOptions o;
    o.threads = req->threads ? req->threads : std::max(1u, cores > 2 ? cores - 2 : 1u);
    o.captured = &captured;
    o.refusal_of = [](uint64_t h) { return host::app::translation_refusal(h); };
    // Counted as each stage finishes (fill_shipped calls `done` serialised), shown about once a second.
    const host::gfx::GplStats before = host::gfx::device_gpl_stats(dev);
    auto last = std::chrono::steady_clock::now() - std::chrono::seconds(2);
    auto report = [&] {
        const host::gfx::GplStats now = host::gfx::device_gpl_stats(dev);
        out->compiled = uint32_t(now.binary_misses - before.binary_misses);
        out->restored = uint32_t(now.binary_hits - before.binary_hits);
        out->seconds = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
        if (req->progress)
            req->progress(out, req->ctx);
    };
    o.done = [&](uint32_t s, const host::app::StageOutcome& r) {
        const size_t k = size_t(L.stages[s].kind);
        ++out->finished;
        switch (r.status) {
        case host::app::FillStatus::built:
            ++out->built[k];
            out->guessed += r.detail.rfind("state guessed", 0) == 0;
            break;
        case host::app::FillStatus::no_translation:
            ++out->refused[k];
            break;
        default:
            ++out->failed[k];
            if (!out->why[0])
                put_why(out->why, sizeof out->why, L.stages[s].name + ": " + r.detail);
            break;
        }
        if (const auto now = std::chrono::steady_clock::now(); now - last >= std::chrono::seconds(1)) {
            last = now;
            report();
        }
    };
    host::app::fill_shipped(dev, rpf, L, which, o);
    report();
    uint32_t failed = 0;
    for (uint32_t f : out->failed)
        failed += f;
    return failed ? 1 : 0;
}

// Tests: pushes one synthetic SDL event at vkx's window (SDL_PushEvent), for vkx_window_pump to hand out. kind is a
// VKX_EVENT_* (KEY: code a scancode; BUTTON: code an SDL button; MOTION: x, y, dx, dy; WHEEL: dy; FOCUS; POINTER),
// or 100 for a close request. 1 pushed, 0 refused by SDL, -1 no window.
extern "C" int32_t vkx_window_test_push(uint32_t kind, int32_t down, uint32_t code, float x, float y, float dx,
                                        float dy) {
    int count = 0;
    SDL_Window** wins = host::gfx::started() ? SDL_GetWindows(&count) : nullptr;
    if (!wins || count < 1) {
        SDL_free(wins);
        return -1;
    }
    const SDL_WindowID id = SDL_GetWindowID(wins[0]);
    SDL_free(wins);
    SDL_Event ev{};
    switch (kind) {
    case VKX_EVENT_KEY:
        ev.type = down ? SDL_EVENT_KEY_DOWN : SDL_EVENT_KEY_UP;
        ev.key.windowID = id;
        ev.key.scancode = SDL_Scancode(code);
        ev.key.down = down != 0;
        break;
    case VKX_EVENT_BUTTON:
        ev.type = down ? SDL_EVENT_MOUSE_BUTTON_DOWN : SDL_EVENT_MOUSE_BUTTON_UP;
        ev.button.windowID = id;
        ev.button.button = Uint8(code);
        ev.button.down = down != 0;
        ev.button.x = x;
        ev.button.y = y;
        break;
    case VKX_EVENT_MOTION:
        ev.type = SDL_EVENT_MOUSE_MOTION;
        ev.motion.windowID = id;
        ev.motion.x = x;
        ev.motion.y = y;
        ev.motion.xrel = dx;
        ev.motion.yrel = dy;
        break;
    case VKX_EVENT_WHEEL:
        ev.type = SDL_EVENT_MOUSE_WHEEL;
        ev.wheel.windowID = id;
        ev.wheel.y = dy;
        ev.wheel.integer_y = Sint32(dy);
        ev.wheel.mouse_x = x;
        ev.wheel.mouse_y = y;
        ev.wheel.direction = SDL_MOUSEWHEEL_NORMAL;
        break;
    case VKX_EVENT_FOCUS:
        ev.type = down ? SDL_EVENT_WINDOW_FOCUS_GAINED : SDL_EVENT_WINDOW_FOCUS_LOST;
        ev.window.windowID = id;
        break;
    case VKX_EVENT_POINTER:
        ev.type = down ? SDL_EVENT_WINDOW_MOUSE_ENTER : SDL_EVENT_WINDOW_MOUSE_LEAVE;
        ev.window.windowID = id;
        break;
    case 100:
        ev.type = SDL_EVENT_WINDOW_CLOSE_REQUESTED;
        ev.window.windowID = id;
        break;
    default:
        return 0;
    }
    return SDL_PushEvent(&ev) ? 1 : 0;
}

// Tests: whether SDL's cursor is visible now.
extern "C" int32_t vkx_window_test_cursor_visible(void) {
    return SDL_CursorVisible() ? 1 : 0;
}
