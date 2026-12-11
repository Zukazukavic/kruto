#pragma once

// The performance HUD: the host's on-screen statistics, as a list of rectangles and glyphs for the window's picture.
// Three levels: the frame rate alone; frame timing (a frame-time graph over the last seconds, its percentiles, and
// where the frame goes: game, render, RHI, GPU); and everything (display, memory, renderer).
//
// The words and units on screen are the ones engine and driver overlays use: FPS, ms, 1% low, draw calls, shaders,
// RHI for the layer between the renderer and the graphics API, GB and MB for binary gigabytes and megabytes.
//
// This file is the HUD's arithmetic and layout only: no Vulkan. PerfHud::frame takes what the host measured for one
// rendered frame; build() lays the HUD out for a picture size and gives the quads perf_hud_draw.h draws. Numbers are
// refreshed four times a second (a digit that changes every frame cannot be read); the graph and the frame number
// follow every frame.

#include <cstdint>
#include <span>
#include <string_view>
#include <vector>

#include "perf_hud_font.h"

namespace host::gfx {

enum class PerfHudLevel : uint8_t { Off, Fps, Frame, Full };
// "off", "fps", "frame", "full" (a setting's value) and back; an unknown name is Off.
PerfHudLevel perf_hud_level(std::string_view name);
const char* perf_hud_level_name(PerfHudLevel level);
// The level a key press moves to: Off, Fps, Frame, Full, Off.
PerfHudLevel next_perf_hud_level(PerfHudLevel level);

// The corner of the picture the HUD sits in, clear of what the game draws there.
enum class PerfHudCorner : uint8_t { TopLeft, TopRight, BottomLeft, BottomRight };
// "top-left", "top-right", "bottom-left", "bottom-right" (a setting's value); an unknown name is TopLeft.
PerfHudCorner perf_hud_corner(std::string_view name);

// One rectangle of the HUD in the picture's pixels: filled, or a glyph's coverage from the atlas. It is the draw's
// instance, byte for byte (perf_hud.vert).
struct PerfHudQuad {
    static constexpr uint16_t kSolid = 0xffff;
    int16_t x = 0, y = 0;
    uint16_t w = 0, h = 0;
    uint16_t u = kSolid, v = 0;         // the atlas texel of its top-left; u == kSolid: filled
    uint8_t r = 0, g = 0, b = 0, a = 0; // sRGB, straight alpha
};
static_assert(sizeof(PerfHudQuad) == 16);

// What the host measured, handed over once per rendered frame. A negative time, a zero size or count, an empty
// string: not known, and the HUD leaves that part out.
struct PerfHudStats {
    uint64_t frame = 0;     // the number this frame's dump is named by
    uint32_t presented = 1; // pictures this frame put on screen: 1, plus the generated ones
    // Where the frame goes: means per rendered frame over the ledger's latest rows (diag/timeline.h), milliseconds.
    float game_ms = -1;   // the main thread's update
    float render_ms = -1; // the render thread recording its command lists
    float submit_ms = -1; // the host translating those lists and submitting them (shown as RHI)
    float gpu_ms = -1;    // the card busy
    float pacing_ms = -1; // presents held back for their cadence (a frame cap or the display)
    // Display.
    uint32_t output_w = 0, output_h = 0;
    float refresh_hz = 0;
    bool hdr = false, vrr = false;
    uint32_t render_w = 0, render_h = 0; // the game's own resolution, where it differs from the output
    char upscaler[24] = "";              // "DLSS Quality"
    uint32_t frame_gen = 1;              // presented pictures per rendered frame when frame generation is on
    // Memory, bytes.
    uint64_t vram_used = 0, vram_budget = 0; // the driver's count of this process on the card, and its budget
    // What the host holds on the card, by what it is for. They need not add up to vram_used: the driver counts what
    // it holds for itself, and leaves out what it has paged out.
    uint64_t vram_textures = 0;    // the game's textures, kept and streamed
    uint64_t vram_targets = 0;     // render targets, depth, and the pools they are placed in
    uint64_t vram_buffers = 0;     // the game's buffers: geometry, acceleration structures, constants
    uint64_t vram_host = 0;        // the host's own tables, heaps and staging (shown as RHI)
    uint64_t vram_paged_out = 0;   // of the host's, at least this much is no longer resident on the card (evicted)
    uint64_t vram_over_budget = 0; // how far past the budget the card's use is
    uint64_t ram_used = 0;
    // Renderer.
    uint32_t draws = 0, dispatches = 0, lists = 0; // this frame's: always known
    static constexpr uint64_t kUnknown = ~0ull;
    uint64_t pipelines = kUnknown;       // shader programs made ready (shown as Shaders)
    uint64_t pipelines_built = kUnknown; // of them, compiled by the driver while the game ran: a running count
    uint64_t io_bytes = kUnknown;        // bytes read from the package, a running count
    uint32_t compiling = 0;              // driver pipeline compiles under way now (the full level names them)
    char adapter[40] = "";               // "RTX 5080"
    char driver[24] = "";                // "620.73"
};

struct HudColour {
    uint8_t r, g, b, a;
};

class PerfHud {
  public:
    PerfHud();
    // A rendered frame ended (was presented) at now_ns, any monotonic clock.
    void frame(uint64_t now_ns, const PerfHudStats& stats);
    // The HUD for a width x height picture, back to front; empty when the level is Off or the picture cannot hold it.
    // The quads index atlas(): the one for this picture's height. Valid until the next call.
    std::span<const PerfHudQuad> build(PerfHudLevel level, uint32_t width, uint32_t height,
                                       PerfHudCorner corner = PerfHudCorner::TopLeft);
    const HudAtlas& atlas() const { return *atlas_; }
    // One line on its own small panel in `corner`, `offset` pixels further in from the corner's edge (below a panel
    // at the top, above one at the bottom); empty when the picture cannot hold it. The quads index atlas() and are
    // valid until the next build() or notice().
    std::span<const PerfHudQuad> notice(std::string_view line, uint32_t width, uint32_t height, PerfHudCorner corner,
                                        int offset = 0);

    // What the numbers on screen say (refreshed with them): for tests, and for anything that wants the HUD's figures.
    struct Shown {
        float fps = 0;          // pictures on screen per second, generated ones included
        float rendered_fps = 0; // rendered frames per second
        // A frame time here is the time a picture is on screen: with frame generation, a rendered frame's time
        // shared among the pictures made of it, so the header, the graph and the percentiles agree with `fps`.
        float frame_ms = 0;    // mean frame time over the last half second (1000 / fps)
        float rendered_ms = 0; // mean rendered frame time over it (1000 / rendered_fps): what the breakdown sums to
        float low_fps = 0;     // the 1% low: the rate of the window's 99th-percentile frame time
        float p50_ms = 0, p95_ms = 0, p99_ms = 0, max_ms = 0; // over the graph's window
        float ceiling_ms = 0;                                 // the graph's full height
        float render_scale = 0; // the game's resolution over the output's, per axis (0.67: 67%); 0: not known
        float draws = 0, dispatches = 0, lists = 0; // means per frame since the last refresh
        float pipelines_per_s = 0, io_mb_per_s = 0;
        enum class Bound : uint8_t { Unknown, Gpu, Game, Render, Paced } bound = Bound::Unknown;
        PerfHudStats stats;
    };
    const Shown& shown() const { return shown_; }

    static constexpr uint64_t kWindowNs = 6'000'000'000ull; // the graph's span and the percentiles' window
    static constexpr uint64_t kRefreshNs = 250'000'000ull;  // how often the numbers change

  private:
    struct Frame {
        uint64_t end_ns = 0;
        uint32_t ns = 0; // its duration (a frame longer than 4 s is held at that)
        uint32_t presented = 1;
    };
    static constexpr uint32_t kFrames = 4096; // 6 s at 680 frames a second
    enum class Align : uint8_t { Left, Right };

    void refresh(uint64_t now_ns);
    int px(float units) const;
    void rect(int x, int y, int w, int h, HudColour c);
    int text_width(HudFont font, std::string_view s, int tracking_64 = 0) const;
    int text(int x, int baseline, HudFont font, std::string_view s, HudColour c, Align align = Align::Left,
             int tracking_64 = 0);
    void layout(PerfHudLevel level, uint32_t width, uint32_t height);
    void graph();
    void frame_number();
    void columns_reset(size_t columns, uint64_t slice_ns);
    void columns_advance(uint64_t slice_index);
    void columns_add(const Frame& f);

    std::vector<Frame> frames_; // a ring: frames_[(head_ - 1 - i) % kFrames] is the i-th latest
    uint32_t head_ = 0, count_ = 0;
    uint64_t last_ns_ = 0, refreshed_ns_ = 0;
    PerfHudStats latest_;
    // Sums since the last refresh.
    uint64_t sum_draws_ = 0, sum_dispatches_ = 0, sum_lists_ = 0, sum_frames_ = 0;
    uint64_t rate_ns_ = 0, rate_pipelines_ = 0, rate_io_ = 0; // the running counts at the last rate sample
    Shown shown_;

    const HudAtlas* atlas_;
    std::vector<PerfHudQuad> quads_;
    std::vector<float> scratch_;
    // The layout the static part of quads_ was made for: rebuilt when any of these changes or the numbers refresh.
    PerfHudLevel built_level_ = PerfHudLevel::Off;
    PerfHudCorner corner_ = PerfHudCorner::TopLeft;
    uint32_t built_w_ = 0, built_h_ = 0;
    uint64_t refreshes_ = 0, built_refresh_ = ~0ull;
    size_t static_quads_ = 0; // quads_ up to here change only with the numbers
    int graph_x_ = 0, graph_y_ = 0, graph_w_ = 0, graph_h_ = 0, graph_bar_ = 0; // 0 wide: this level has no graph
    int frame_right_ = 0, frame_baseline_ = 0; // where the frame number goes; 0: nowhere
    // The graph's columns, kept as frames come: a ring over slices of time, columns_[i % size] the longest frame (ns)
    // that overlaps slice i; column_newest_ is the latest slice a frame has reached. No slice length: no graph.
    std::vector<uint32_t> columns_;
    uint64_t column_slice_ns_ = 0, column_newest_ = 0;
    std::vector<PerfHudQuad> guides_; // the graph's scale lines and their names: drawn over the columns
};

} // namespace host::gfx
