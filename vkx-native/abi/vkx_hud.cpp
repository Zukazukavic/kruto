// The C ABI's performance HUD (0.19): the shared port's HUD feed (app/src/perf_hud_feed.cpp) without its mod overlay.
// The level and corner come from vkx_start, F9 on vkx's window steps the level (off, fps, frame, full, off), and the HUD
// is drawn on the presented picture only, never in a frame the game reads back. With it, at any level, a one-line
// notice while the driver compiles pipelines (the full level names them in its panel instead).
#include "vkx.h"
#include "vkx_hud.h"

#include "diag/timeline.h"
#include "gfx/d3d12_xs.h"
#include "gfx/perf_hud.h"
#include "gfx/vk_backend.h"
#include "os/self.h"
#include "runlog.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <vector>

namespace {

namespace tl = diag::tl;
using host::gfx::PerfHud;
using host::gfx::PerfHudLevel;
using host::gfx::PerfHudStats;

std::atomic<uint8_t> g_level{uint8_t(PerfHudLevel::Off)};
std::atomic<uint8_t> g_corner{uint8_t(host::gfx::PerfHudCorner::TopLeft)};
std::atomic<uint64_t> g_drawn{0}; // presents the HUD put quads on
std::atomic<bool> g_notice_on{true};
std::atomic<uint64_t> g_notice_presents{0};
std::atomic<uint32_t> g_compiling{0};
constexpr uint64_t kNoticeLingerNs = 2'000'000'000ull; // the notice stays this long after the last compile

// The presenting thread's: whether the driver is compiling, as the notice shows it.
struct Compiles {
    uint64_t last_finished = 0, base = 0, active_ns = 0;
    bool seen = false, showing = false;
    uint32_t in_flight = 0;
    uint64_t done = 0; // finished since the notice came up

    void look(uint64_t now) {
        uint64_t finished = 0;
        vkx_pipeline_compiles(&in_flight, &finished);
        const bool moved = in_flight > 0 || (seen && finished != last_finished);
        if (moved) {
            if (!showing)
                base = seen ? last_finished : finished;
            showing = true;
            active_ns = now;
        } else if (showing && now - active_ns >= kNoticeLingerNs) {
            showing = false;
        }
        last_finished = finished;
        seen = true;
        done = finished - base;
    }
};

// Where the frame goes, from the ledger's rows written since the last look (diag/timeline.h LedgerTotals). vkx opens
// no run folder, so the ledger has no rows and these stay unknown unless a host opens one.
struct LedgerMeans {
    tl::LedgerTotals last;
    bool have_last = false;
    uint32_t sim = 0, render_record = 0, gpu_busy = 0;
    float game_ms = -1, render_ms = -1, submit_ms = -1, gpu_ms = -1, pacing_ms = -1;

    void look() {
        tl::LedgerTotals now;
        if (!tl::ledger_totals(&now))
            return;
        if (!sim)
            sim = tl::ledger_column_id("g_sim_us");
        if (!render_record)
            render_record = tl::ledger_column_id("g_render_record_us");
        if (!gpu_busy)
            gpu_busy = tl::ledger_column_id("gpu_busy_us");
        if (have_last && now.rows > last.rows) {
            const double rows = double(now.rows - last.rows);
            auto column_ms = [&](uint32_t id, float before) {
                const uint64_t n = id ? now.col_rows[id] - last.col_rows[id] : 0;
                return n ? float(double(now.col[id] - last.col[id]) / double(n) * 1e-3) : before;
            };
            auto bucket_ms = [&](tl::Bucket b) {
                return float(double(now.bucket_ns[size_t(b)] - last.bucket_ns[size_t(b)]) / rows * 1e-6);
            };
            game_ms = column_ms(sim, game_ms);
            render_ms = column_ms(render_record, render_ms);
            gpu_ms = column_ms(gpu_busy, gpu_ms);
            submit_ms = bucket_ms(tl::Bucket::close) + bucket_ms(tl::Bucket::submit) + bucket_ms(tl::Bucket::flush);
            pacing_ms = bucket_ms(tl::Bucket::pacing);
        }
        if (!have_last || now.rows > last.rows) {
            last = now;
            have_last = true;
        }
    }
};

// The presenting thread's: the HUD, and what it reads less often than every frame.
struct Feed {
    PerfHud hud;
    LedgerMeans ledger;
    uint64_t detail_ns = 0, ram_ns = 0;
    uint64_t ram_bytes = 0, pipelines = PerfHudStats::kUnknown, pipelines_built = PerfHudStats::kUnknown;
};

uint64_t now_ns() {
    return uint64_t(
        std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch())
            .count());
}

} // namespace

namespace vkx {

void hud_configure(uint32_t level, uint32_t corner, bool compile_notice) {
    g_notice_on.store(compile_notice, std::memory_order_release);
    g_level.store(uint8_t(level <= VKX_HUD_FULL ? level : VKX_HUD_OFF), std::memory_order_release);
    g_corner.store(uint8_t(corner <= VKX_HUD_BOTTOM_RIGHT ? corner : VKX_HUD_TOP_LEFT), std::memory_order_release);
}

void hud_next_level() {
    uint8_t level = g_level.load(std::memory_order_acquire);
    while (!g_level.compare_exchange_weak(level, uint8_t(host::gfx::next_perf_hud_level(PerfHudLevel(level))),
                                          std::memory_order_acq_rel)) {
    }
    host::app::runlog_line(false, "vkx: performance overlay %s (F9)",
                           host::gfx::perf_hud_level_name(PerfHudLevel(g_level.load(std::memory_order_acquire))));
}

void hud_attach(host::gfx::VkDeviceContext& dev) {
    dev.set_present_hud([&dev](const host::gfx::VkDeviceContext::PresentHudPicture& picture) {
        static Feed* feed = nullptr; // the presenting thread's only; a HUD switched off keeps nothing
        static PerfHud* notice_hud = nullptr; // the compile notice's own, so the HUD's layout is kept
        static Compiles compiles;
        static std::vector<host::gfx::PerfHudQuad> combined;
        const PerfHudLevel level = PerfHudLevel(g_level.load(std::memory_order_acquire));
        const auto corner = host::gfx::PerfHudCorner(g_corner.load(std::memory_order_acquire));
        const uint64_t now = now_ns();
        compiles.look(now);
        g_compiling.store(compiles.in_flight, std::memory_order_relaxed);
        // The notice's quads (`offset` pixels in from the corner's edge), or empty.
        auto notice = [&](int offset) -> std::span<const host::gfx::PerfHudQuad> {
            if (!g_notice_on.load(std::memory_order_acquire) || !compiles.showing) {
                delete notice_hud;
                notice_hud = nullptr;
                return {};
            }
            if (!notice_hud)
                notice_hud = new PerfHud;
            char line[96];
            std::snprintf(line, sizeof line, "Building shaders: %u in progress, %llu done", compiles.in_flight,
                          (unsigned long long)compiles.done);
            auto q = notice_hud->notice(line, picture.width, picture.height, corner, offset);
            if (!q.empty())
                g_notice_presents.fetch_add(1, std::memory_order_relaxed);
            return q;
        };
        if (level == PerfHudLevel::Off) {
            delete feed;
            feed = nullptr;
            const auto q = notice(0);
            if (q.empty())
                return host::gfx::VkDeviceContext::PresentHud{};
            return host::gfx::VkDeviceContext::PresentHud{q, &notice_hud->atlas()};
        }
        if (!feed)
            feed = new Feed;
        Feed& f = *feed;
        // What takes a lock, a driver query or a file read, as often as the HUD's numbers change.
        const bool detail = !f.detail_ns || now - f.detail_ns >= PerfHud::kRefreshNs;
        PerfHudStats stats;
        dev.perf_hud_stats(stats, detail);
        if (detail) {
            f.detail_ns = now;
            f.ledger.look();
            // Programs made ready, and the ones the driver had to compile while the game ran (the store had none).
            const host::gfx::GplStats gpl = host::gfx::active_gpl_stats();
            f.pipelines = uint64_t(gpl.pr_built) + gpl.fs_built + gpl.compute_resident;
            f.pipelines_built = gpl.binary_misses;
            if (!f.ram_ns || now - f.ram_ns >= 1'000'000'000ull) {
                f.ram_ns = now;
                f.ram_bytes = host::os::resident_bytes();
            }
        }
        stats.frame = picture.frame;
        stats.output_w = picture.width;
        stats.output_h = picture.height;
        // The game's own picture where the upscaler does not say and the host scales it to the window.
        if (!stats.render_w && (picture.source_width != picture.width || picture.source_height != picture.height)) {
            stats.render_w = picture.source_width;
            stats.render_h = picture.source_height;
        }
        stats.game_ms = f.ledger.game_ms;
        stats.render_ms = f.ledger.render_ms;
        stats.submit_ms = f.ledger.submit_ms;
        stats.gpu_ms = f.ledger.gpu_ms;
        stats.pacing_ms = f.ledger.pacing_ms;
        stats.ram_used = f.ram_bytes;
        stats.pipelines = f.pipelines;
        stats.pipelines_built = f.pipelines_built;
        // Streaming (io_bytes) stays unknown: the package reads are the host's (nativ64's storage), not vkx's.
        stats.compiling = compiles.in_flight;
        f.hud.frame(now, stats);
        const auto quads = f.hud.build(level, picture.width, picture.height, corner);
        if (!quads.empty())
            g_drawn.fetch_add(1, std::memory_order_relaxed);
        if (level == PerfHudLevel::Full) // its panel names the compiles
            return host::gfx::VkDeviceContext::PresentHud{quads, &f.hud.atlas()};
        // The notice beside a smaller panel: past the panel (its first quad) and a gap.
        const int gap = int(std::max<uint32_t>(4, picture.height / 135));
        const auto q = notice(quads.empty() ? 0 : int(quads[0].h) + gap);
        if (q.empty())
            return host::gfx::VkDeviceContext::PresentHud{quads, &f.hud.atlas()};
        combined.assign(quads.begin(), quads.end());
        combined.insert(combined.end(), q.begin(), q.end());
        return host::gfx::VkDeviceContext::PresentHud{combined, &f.hud.atlas()};
    });
}

} // namespace vkx

extern "C" int32_t vkx_hud(int32_t set_level, VkxHudState* out) {
    if (set_level >= VKX_HUD_OFF && set_level <= VKX_HUD_FULL)
        g_level.store(uint8_t(set_level), std::memory_order_release);
    if (!out)
        return 0;
    if (out->struct_size < sizeof(VkxHudState))
        return -1;
    out->level = g_level.load(std::memory_order_acquire);
    out->corner = g_corner.load(std::memory_order_acquire);
    out->presents_drawn = g_drawn.load(std::memory_order_relaxed);
    out->notice_presents = g_notice_presents.load(std::memory_order_relaxed);
    out->compile_notice = g_notice_on.load(std::memory_order_acquire) ? 1 : 0;
    out->compiling = g_compiling.load(std::memory_order_relaxed);
    return 0;
}

// Tests (not in vkx.h, as vkx_window_test_push): presents `frames` pictures of a black width x height image of vkx's
// own through the title's present path, so the HUD feed runs as at a title's presents. The number of presents that
// completed, or -1 before vkx_start, -2 when the image could not be made.
extern "C" int32_t vkx_hud_test_present(uint32_t frames, uint32_t width, uint32_t height) {
    auto* dev = host::gfx::started() ? host::gfx::active_device() : nullptr;
    if (!dev)
        return -1;
    host::gfx::D3D12ResourceDesc desc{};
    desc.dimension = 3; // TEXTURE2D
    desc.width = width;
    desc.height = height;
    desc.depth_or_array_size = 1;
    desc.mip_levels = 1;
    desc.format = 28; // DXGI_FORMAT_R8G8B8A8_UNORM
    desc.sample_desc = {1, 0};
    desc.flags = 0x1; // ALLOW_RENDER_TARGET
    std::string why;
    host::gfx::Image* img = dev->create_image(desc, why);
    if (!img)
        return -2;
    int32_t done = 0;
    for (uint32_t i = 0; i < frames; ++i) {
        host::gfx::PresentRequest req;
        req.source = img;
        req.src_rect = host::gfx::D3D12Rect{0, 0, int32_t(width), int32_t(height)};
        bool shown = false;
        if (dev->present(req, &shown) == 0)
            ++done;
    }
    img->release();
    return done;
}

// Tests (not in vkx.h): marks the window hidden (1) or shown (0) as SDL's minimized/hidden/occluded events do, so the
// next presents take the hidden-window path (images released, not presented; gpu.present_skipped). 0, or -1 before
// vkx_start.
extern "C" int32_t vkx_window_test_hidden(int32_t hidden) {
    auto* dev = host::gfx::started() ? host::gfx::active_device() : nullptr;
    if (!dev)
        return -1;
    dev->set_window_hidden_for_test(hidden != 0);
    return 0;
}
