#include "perf_hud.h"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>

namespace host::gfx {
namespace {

// The palette: sRGB, straight alpha. One accent for data, amber and red for what is out of line, three greys for text
// (the faintest is 4.7:1 on the panel with a white scene behind it, 5.9:1 with a black one).
constexpr HudColour kPanel{9, 11, 15, 230}, kHair{255, 255, 255, 26}, kRule{255, 255, 255, 18},
    kTrack{255, 255, 255, 20}, kPlot{255, 255, 255, 10}, kGuide{255, 255, 255, 34}, kText{240, 243, 247, 255},
    kLabel{164, 172, 184, 255}, kDim{132, 141, 154, 255}, kAccent{96, 190, 255, 255}, kWarn{247, 187, 70, 255},
    kBad{244, 96, 96, 255};
// The card's memory by what it is for: four hues that are none of the warning colours, and a grey for the rest.
constexpr HudColour kMemTextures{96, 190, 255, 255}, kMemTargets{167, 139, 250, 255}, kMemBuffers{74, 208, 178, 255},
    kMemHost{134, 144, 160, 255}, kMemOther{255, 255, 255, 56};
// Memory the driver has paged off the card is named once it is this much (less is the two counts' sampling apart).
constexpr uint64_t kPagedOutNamed = 16ull << 20;
constexpr uint8_t kBarBodyAlpha = 64; // a graph column under its bright cap

// A frame this many times the window's median is drawn amber (the pacer's own hitch line, frame_pacing.cpp), and red.
constexpr float kSlowFrame = 1.5f, kVerySlowFrame = 2.5f;
// The graph's full height, the first of these that holds the 95th percentile with room to spare; and the lines drawn
// across it: 144, 60, 30 and 15 frames a second, then round numbers.
constexpr float kCeilings[] = {8.33f, 16.67f, 33.33f, 50.0f, 66.67f, 100.0f, 200.0f, 500.0f, 1000.0f, 4000.0f};
constexpr float kGuides[] = {1000.0f, 500.0f, 200.0f, 100.0f, 66.67f, 33.33f, 16.67f, 6.94f};
// What bounds the frame, on the refresh's means (diag/perf.py gives the same verdicts per frame, after the run): the
// card busy this much of the frame, else a game thread working this much of it, else this much of it held back.
constexpr float kGpuBound = 0.90f, kCpuBound = 0.85f, kPacedBound = 0.25f;

float ceiling_for(float ms) {
    for (float c : kCeilings)
        if (c >= ms)
            return c;
    return kCeilings[std::size(kCeilings) - 1];
}

// The next code point of UTF-8 `s` from `i` (ASCII and the two- and three-byte forms the HUD's symbols use).
uint32_t next_code_point(std::string_view s, size_t& i) {
    const auto b0 = static_cast<unsigned char>(s[i++]);
    if (b0 < 0x80)
        return b0;
    auto cont = [&](uint32_t acc) {
        if (i < s.size() && (static_cast<unsigned char>(s[i]) & 0xc0) == 0x80)
            return (acc << 6) | (static_cast<unsigned char>(s[i++]) & 0x3fu);
        return 0xfffdu;
    };
    if ((b0 & 0xe0) == 0xc0)
        return cont(b0 & 0x1fu);
    if ((b0 & 0xf0) == 0xe0) {
        const uint32_t a = cont(b0 & 0x0fu);
        return a == 0xfffdu ? a : cont(a);
    }
    return 0xfffdu;
}

// 8412 -> "8,412".
std::string grouped(uint64_t v) {
    char digits[32];
    const int n = std::snprintf(digits, sizeof digits, "%llu", static_cast<unsigned long long>(v));
    std::string out;
    for (int i = 0; i < n; ++i) {
        if (i && (n - i) % 3 == 0)
            out += ',';
        out += digits[i];
    }
    return out;
}

// A time or a rate with the digits that matter: 9.7, 25.5, 174.
std::string short_number(float v) {
    char b[32];
    std::snprintf(b, sizeof b, v >= 99.95f ? "%.0f" : "%.1f", double(v));
    return b;
}

std::string upper(std::string_view s) {
    std::string out(s);
    for (char& c : out)
        if (c >= 'a' && c <= 'z')
            c = char(c - 'a' + 'A');
    return out;
}

} // namespace

PerfHudLevel perf_hud_level(std::string_view name) {
    for (PerfHudLevel l : {PerfHudLevel::Fps, PerfHudLevel::Frame, PerfHudLevel::Full})
        if (name == perf_hud_level_name(l))
            return l;
    return PerfHudLevel::Off;
}

const char* perf_hud_level_name(PerfHudLevel level) {
    switch (level) {
    case PerfHudLevel::Fps:
        return "fps";
    case PerfHudLevel::Frame:
        return "frame";
    case PerfHudLevel::Full:
        return "full";
    case PerfHudLevel::Off:
        break;
    }
    return "off";
}

PerfHudLevel next_perf_hud_level(PerfHudLevel level) {
    return level == PerfHudLevel::Full ? PerfHudLevel::Off : PerfHudLevel(uint8_t(level) + 1);
}

PerfHudCorner perf_hud_corner(std::string_view name) {
    return name == "top-right"      ? PerfHudCorner::TopRight
           : name == "bottom-left"  ? PerfHudCorner::BottomLeft
           : name == "bottom-right" ? PerfHudCorner::BottomRight
                                    : PerfHudCorner::TopLeft;
}

PerfHud::PerfHud() : frames_(kFrames), atlas_(&hud_atlas(0)) {
    quads_.reserve(4096);
}

void PerfHud::frame(uint64_t now_ns, const PerfHudStats& stats) {
    latest_ = stats;
    if (last_ns_ && now_ns > last_ns_) {
        Frame& f = frames_[head_];
        f.end_ns = now_ns;
        f.ns = uint32_t(std::min<uint64_t>(now_ns - last_ns_, 4'000'000'000ull));
        f.presented = std::max(1u, stats.presented);
        head_ = (head_ + 1) % kFrames;
        count_ = std::min(count_ + 1, kFrames);
        sum_draws_ += stats.draws;
        sum_dispatches_ += stats.dispatches;
        sum_lists_ += stats.lists;
        ++sum_frames_;
        if (column_slice_ns_)
            columns_add(f);
    }
    last_ns_ = now_ns;
    if (!refreshed_ns_ || now_ns - refreshed_ns_ >= kRefreshNs)
        refresh(now_ns);
}

void PerfHud::refresh(uint64_t now_ns) {
    Shown s = shown_;
    s.stats = latest_;
    // The window's frame times, and the rates over the last half second (at least two frames). A frame time is the
    // time a picture is on screen: a rendered frame's, shared among the pictures frame generation made of it.
    scratch_.clear();
    uint64_t recent_ns = 0, recent_frames = 0, recent_presented = 0;
    for (uint32_t i = 0; i < count_; ++i) {
        const Frame& f = frames_[(head_ + kFrames - 1 - i) % kFrames];
        if (now_ns - f.end_ns >= kWindowNs)
            break;
        scratch_.push_back(float(f.ns) * 1e-6f / float(f.presented));
        if (recent_ns < 500'000'000ull || recent_frames < 2) {
            recent_ns += f.ns;
            ++recent_frames;
            recent_presented += f.presented;
        }
    }
    if (recent_ns) {
        s.rendered_fps = float(double(recent_frames) * 1e9 / double(recent_ns));
        s.fps = float(double(recent_presented) * 1e9 / double(recent_ns));
        s.frame_ms = float(double(recent_ns) * 1e-6 / double(recent_presented));
        s.rendered_ms = float(double(recent_ns) * 1e-6 / double(recent_frames));
    } else {
        s.rendered_fps = s.fps = s.frame_ms = s.rendered_ms = 0;
    }
    if (!scratch_.empty()) {
        std::sort(scratch_.begin(), scratch_.end());
        const size_t n = scratch_.size();
        auto at = [&](double q) { return scratch_[std::min(n - 1, size_t(q * double(n)))]; };
        s.p50_ms = at(0.50);
        s.p95_ms = at(0.95);
        s.p99_ms = at(0.99);
        s.max_ms = scratch_[n - 1];
        s.low_fps = s.p99_ms > 0 ? 1000.0f / s.p99_ms : 0;
        // The ceiling rises as soon as the frames need it and falls only once they are well clear of the lower one,
        // so a rate on the edge of two scales does not make the graph jump.
        const float rise = ceiling_for(s.p95_ms * 1.15f), fall = ceiling_for(s.p95_ms * 1.4f);
        s.ceiling_ms = (s.ceiling_ms <= 0 || rise > s.ceiling_ms) ? rise : std::min(s.ceiling_ms, fall);
    } else {
        s.p50_ms = s.p95_ms = s.p99_ms = s.max_ms = s.low_fps = 0;
        s.ceiling_ms = kCeilings[2];
    }
    if (sum_frames_) {
        s.draws = float(double(sum_draws_) / double(sum_frames_));
        s.dispatches = float(double(sum_dispatches_) / double(sum_frames_));
        s.lists = float(double(sum_lists_) / double(sum_frames_));
        sum_draws_ = sum_dispatches_ = sum_lists_ = sum_frames_ = 0;
    }
    // The running counts as rates, over a second or more.
    if (!rate_ns_) {
        rate_ns_ = now_ns;
        rate_pipelines_ = latest_.pipelines_built;
        rate_io_ = latest_.io_bytes;
    } else if (now_ns - rate_ns_ >= 1'000'000'000ull) {
        const double seconds = double(now_ns - rate_ns_) * 1e-9;
        auto rate = [&](uint64_t now, uint64_t before) {
            return (now == PerfHudStats::kUnknown || before == PerfHudStats::kUnknown || now < before)
                       ? 0.0
                       : double(now - before) / seconds;
        };
        s.pipelines_per_s = float(rate(latest_.pipelines_built, rate_pipelines_));
        s.io_mb_per_s = float(rate(latest_.io_bytes, rate_io_) / (1024.0 * 1024.0));
        rate_ns_ = now_ns;
        rate_pipelines_ = latest_.pipelines_built;
        rate_io_ = latest_.io_bytes;
    }
    s.render_scale = 0;
    if (const PerfHudStats& t = s.stats; t.render_w && t.render_h && t.output_w && t.output_h)
        s.render_scale =
            float(std::sqrt(double(t.render_w) * double(t.render_h) / (double(t.output_w) * double(t.output_h))));
    s.bound = Shown::Bound::Unknown;
    if (const float interval = s.rendered_ms; interval > 0) {
        const PerfHudStats& t = s.stats;
        if (t.gpu_ms >= kGpuBound * interval)
            s.bound = Shown::Bound::Gpu;
        else if (std::max(t.game_ms, t.render_ms) >= kCpuBound * interval)
            s.bound = t.game_ms >= t.render_ms ? Shown::Bound::Game : Shown::Bound::Render;
        else if (t.pacing_ms >= kPacedBound * interval)
            s.bound = Shown::Bound::Paced;
    }
    shown_ = s;
    refreshed_ns_ = now_ns;
    ++refreshes_;
}

// ---------------------------------------------------------------- drawing

int PerfHud::px(float units) const {
    return int(std::lround(double(units) * double(atlas_->scale_milli) / 1000.0));
}

void PerfHud::rect(int x, int y, int w, int h, HudColour c) {
    if (w <= 0 || h <= 0)
        return;
    PerfHudQuad q;
    q.x = int16_t(x);
    q.y = int16_t(y);
    q.w = uint16_t(w);
    q.h = uint16_t(h);
    q.r = c.r, q.g = c.g, q.b = c.b, q.a = c.a;
    quads_.push_back(q);
}

int PerfHud::text_width(HudFont font, std::string_view s, int tracking_64) const {
    int pen = 0, glyphs = 0;
    for (size_t i = 0; i < s.size(); ++glyphs)
        pen += atlas_->glyph(font, next_code_point(s, i)).advance_64 + tracking_64;
    return glyphs ? (pen - tracking_64 + 32) >> 6 : 0;
}

// Each glyph alone, on a pen kept in 1/64 pixel and snapped to a pixel per glyph (the atlas is copied, not filtered).
int PerfHud::text(int x, int baseline, HudFont font, std::string_view s, HudColour c, Align align, int tracking_64) {
    const int width = text_width(font, s, tracking_64);
    int pen = (align == Align::Right ? x - width : x) * 64;
    for (size_t i = 0; i < s.size();) {
        const HudGlyph& g = atlas_->glyph(font, next_code_point(s, i));
        if (g.w && g.h) {
            PerfHudQuad q;
            q.x = int16_t(((pen + 32) >> 6) + g.left);
            q.y = int16_t(baseline + g.top);
            q.w = g.w;
            q.h = g.h;
            q.u = g.x;
            q.v = g.y;
            q.r = c.r, q.g = c.g, q.b = c.b, q.a = c.a;
            quads_.push_back(q);
        }
        pen += g.advance_64 + tracking_64;
    }
    return width;
}

std::span<const PerfHudQuad> PerfHud::build(PerfHudLevel level, uint32_t width, uint32_t height, PerfHudCorner corner) {
    if (level == PerfHudLevel::Off)
        return {};
    atlas_ = &hud_atlas_for_rows(height);
    if (level != built_level_ || width != built_w_ || height != built_h_ || refreshes_ != built_refresh_ ||
        corner != corner_) {
        corner_ = corner;
        quads_.clear();
        graph_w_ = frame_right_ = 0;
        layout(level, width, height);
        if (!graph_w_) {
            columns_.clear();
            column_slice_ns_ = 0;
        }
        static_quads_ = quads_.size();
        built_level_ = level;
        built_w_ = width;
        built_h_ = height;
        built_refresh_ = refreshes_;
    }
    quads_.resize(static_quads_);
    if (quads_.empty())
        return {};
    if (graph_w_)
        graph();
    if (frame_right_)
        frame_number();
    return quads_;
}

std::span<const PerfHudQuad> PerfHud::notice(std::string_view line, uint32_t width, uint32_t height,
                                             PerfHudCorner corner, int offset) {
    atlas_ = &hud_atlas_for_rows(height);
    built_level_ = PerfHudLevel::Off; // build() lays its panel out again after this
    quads_.clear();
    static_quads_ = 0;
    graph_w_ = frame_right_ = 0;
    const int margin = px(24), pad = px(10), hair = std::max(1, px(1));
    const int text_w = text_width(HudFont::Label, line);
    const int w = text_w + 2 * pad + px(14), h = px(15) + 2 * pad;
    const bool at_right = corner == PerfHudCorner::TopRight || corner == PerfHudCorner::BottomRight,
               at_bottom = corner == PerfHudCorner::BottomLeft || corner == PerfHudCorner::BottomRight;
    const int x = at_right ? int(width) - w - margin : margin;
    const int y = at_bottom ? int(height) - h - margin - offset : margin + offset;
    if (x < 0 || y < 0 || x + w > int(width) || y + h > int(height))
        return {};
    rect(x, y, w, h, kPanel);
    rect(x, y, w, hair, kHair);
    rect(x, y + h - hair, w, hair, kHair);
    rect(x, y + hair, hair, h - 2 * hair, kHair);
    rect(x + w - hair, y + hair, hair, h - 2 * hair, kHair);
    rect(x + pad, y + pad + px(4), px(6), px(6), kWarn); // the amber mark of work under way
    text(x + pad + px(14), y + pad + px(12), HudFont::Label, line, kText);
    return quads_;
}

// Everything that changes only with the numbers. Lengths are in HUD units (a pixel at 1080 rows), through px().
void PerfHud::layout(PerfHudLevel level, uint32_t width, uint32_t height) {
    const Shown& s = shown_;
    const PerfHudStats& st = s.stats;
    const int x0 = px(24), y0 = px(24), pad = px(16), hair = std::max(1, px(1));
    // The small panel holds a three-figure rate beside its frame time and 1% low; a fourth figure widens it by one.
    const int panel_w =
        level != PerfHudLevel::Fps
            ? px(372)
            : px(304) + (s.fps >= 999.5f ? (atlas_->glyph(HudFont::Display, '0').advance_64 + 32) >> 6 : 0);
    const int ix = x0 + pad, iw = panel_w - 2 * pad, right = ix + iw;
    const int caps_track = int(std::lround(11.0 * 0.09 * 64.0 * double(atlas_->scale_milli) / 1000.0));
    const int row = px(21), label_w = px(92);
    using enum HudFont;
    const Align R = Align::Right;

    const size_t panel_at = quads_.size();
    quads_.resize(panel_at + 5); // the panel and its four edges, sized once the height is known
    int y = y0 + pad;

    auto section = [&](std::string_view title, std::string_view tag = {}, HudColour tag_colour = kDim) {
        y += px(22);
        text(ix, y, Caps, title, kDim, Align::Left, caps_track);
        if (!tag.empty())
            text(right, y, Caps, tag, tag_colour, R, caps_track);
        y += px(7);
        rect(ix, y, iw, hair, kRule);
        y += px(6);
    };
    // A name, its number (and unit) at a fixed column, and a quieter note at the right edge.
    auto line = [&](std::string_view name, std::string_view value, std::string_view note = {},
                    HudColour note_colour = kDim, std::string_view unit = {}) {
        const int base = y + px(15);
        text(ix, base, Label, name, kLabel);
        const int value_w = text(ix + label_w, base, Value, value, kText);
        text(ix + label_w + value_w, base, Label, unit, kDim);
        if (!note.empty())
            text(right, base, Label, note, note_colour, R);
        y += row;
    };
    // A number and its unit at the right edge, the unit quieter: every measured amount on the panel reads this way.
    auto amount = [&](int base, std::string_view value, std::string_view unit, HudColour colour = kText) {
        const int unit_w = text(right, base, Label, unit, kDim, R);
        return unit_w + text(right - unit_w, base, Value, value, colour, R);
    };
    // A name and its amount: a row of a section whose numbers are a column at the right edge.
    auto sized = [&](std::string_view name, std::string_view value, std::string_view unit, HudColour colour = kText) {
        text(ix, y + px(15), Label, name, kLabel);
        amount(y + px(15), value, unit, colour);
        y += row;
    };
    // A name, a bar filled to `fraction`, and its number and unit in `room` units at the right edge.
    auto bar = [&](std::string_view name, float fraction, HudColour colour, std::string_view value,
                   std::string_view unit, float room) {
        const int base = y + px(15), bx = ix + label_w, bw = iw - label_w - px(room);
        rect(bx, y + px(8), bw, px(6), kTrack);
        rect(bx, y + px(8), int(std::lround(double(bw) * std::clamp(double(fraction), 0.0, 1.0))), px(6), colour);
        text(ix, base, Label, name, kLabel);
        amount(base, value, unit);
        y += row;
    };

    // The frame rate, the frame time beside it, and the 1% low under that: each with its unit.
    const int head = y + px(34);
    char buf[96];
    std::snprintf(buf, sizeof buf, "%.0f", double(s.fps));
    const int fps_w = text(ix - px(1), head, Display, buf, kText);
    text(ix + fps_w + px(8), head, Caps, "FPS", kDim, Align::Left, caps_track);
    const int ms_w = text(right, head - px(18), Label, " ms", kDim, R);
    text(right - ms_w, head - px(18), Figure, short_number(s.frame_ms), kText, R);
    const int low_w = amount(head, short_number(s.low_fps), " FPS");
    text(right - low_w - px(7), head, Caps, "1% LOW", kDim, R, caps_track);
    y = head + px(14);

    if (level != PerfHudLevel::Fps) {
        // The graph (drawn every frame: graph()), a gutter for its scale, then the window's percentiles.
        graph_bar_ = std::max(2, int(std::lround(1.5 * double(atlas_->scale_milli) / 1000.0)));
        graph_x_ = ix;
        graph_y_ = y;
        graph_h_ = px(64);
        graph_w_ = (iw - px(30)) / graph_bar_ * graph_bar_;
        if (const size_t columns = size_t(graph_w_ / graph_bar_);
            columns != columns_.size() || column_slice_ns_ != kWindowNs / columns)
            columns_reset(columns, kWindowNs / columns);
        // Up to three lines of the scale, from the top, each named in the gutter (kept apart: over the columns).
        {
            const size_t at = quads_.size();
            const float full = s.ceiling_ms > 0 ? s.ceiling_ms : kCeilings[2];
            int lines = 0;
            for (float g : kGuides) {
                if (g > full * 1.001f || g <= full * 0.2f || lines == 3)
                    continue;
                ++lines;
                const int ly =
                    std::max(graph_y_, graph_y_ + graph_h_ - int(std::lround(double(graph_h_) * double(g / full))));
                rect(graph_x_, ly, graph_w_ + px(4), hair, kGuide);
                text(right, ly + px(4), Caps, short_number(g), kDim, R);
            }
            guides_.assign(quads_.begin() + std::ptrdiff_t(at), quads_.end());
            quads_.resize(at);
        }
        y += graph_h_ + px(6);
        const std::pair<const char*, float> stats[] = {
            {"P50", s.p50_ms}, {"P95", s.p95_ms}, {"P99", s.p99_ms}, {"MAX", s.max_ms}};
        for (int i = 0; i < 4; ++i) {
            const int cx = ix + int(std::lround(double(i) * double(iw) / 4.0));
            const int name_w = text(cx, y + px(13), Caps, stats[i].first, kDim, Align::Left, caps_track);
            text(cx + name_w + px(6), y + px(13), Value, short_number(stats[i].second), kText);
        }
        y += px(21);

        if (st.game_ms >= 0 || st.render_ms >= 0 || st.submit_ms >= 0 || st.gpu_ms >= 0) {
            using Bound = Shown::Bound;
            const char* tag = s.bound == Bound::Gpu      ? "GPU BOUND"
                              : s.bound == Bound::Game   ? "CPU BOUND \xc2\xb7 GAME THREAD"
                              : s.bound == Bound::Render ? "CPU BOUND \xc2\xb7 RENDER THREAD"
                              : s.bound == Bound::Paced  ? "FRAME LIMITED"
                                                         : "";
            section("FRAME TIME", tag, s.bound == Bound::Paced ? kDim : kWarn);
            // The work of a rendered frame, on the graph's scale times the pictures made of each frame.
            const float full = (s.ceiling_ms > 0 ? s.ceiling_ms : 1.0f) *
                               (s.rendered_fps > 0 ? std::max(1.0f, std::round(s.fps / s.rendered_fps)) : 1.0f);
            auto time_row = [&](const char* name, float ms, bool bounds) {
                if (ms >= 0)
                    bar(name, ms / full, bounds ? kWarn : kAccent, short_number(ms), " ms", 62);
            };
            time_row("Game", st.game_ms, s.bound == Bound::Game);
            time_row("Render", st.render_ms, s.bound == Bound::Render);
            // The host between the game's renderer and Vulkan is what an engine calls its RHI.
            time_row("RHI", st.submit_ms, false);
            time_row("GPU", st.gpu_ms, s.bound == Bound::Gpu);
        }
    }

    if (level == PerfHudLevel::Full) {
        if (st.output_w && st.output_h) {
            section("DISPLAY");
            std::string note;
            auto add = [&](const std::string& part) { note += (note.empty() ? "" : " \xc2\xb7 ") + part; };
            if (st.refresh_hz > 0) {
                std::snprintf(buf, sizeof buf, "%.0f Hz", double(st.refresh_hz));
                add(buf);
            }
            add(st.hdr ? "HDR" : "SDR");
            if (st.vrr)
                add("VRR");
            std::snprintf(buf, sizeof buf, "%u \xc3\x97 %u", st.output_w, st.output_h);
            line("Output", buf, note);
            if (st.render_w && st.render_h) {
                // The game's resolution, the upscaler, and the scale per axis (the screen percentage).
                std::string how = st.upscaler;
                if (s.render_scale > 0) {
                    std::snprintf(buf, sizeof buf, "%.0f%%", double(s.render_scale) * 100.0);
                    how += (how.empty() ? "" : " \xc2\xb7 ") + std::string(buf);
                }
                std::snprintf(buf, sizeof buf, "%u \xc3\x97 %u", st.render_w, st.render_h);
                line("Render", buf, how);
            } else if (st.upscaler[0]) {
                line("Upscaler", st.upscaler);
            }
            if (st.frame_gen > 1) {
                std::snprintf(buf, sizeof buf, "%u\xc3\x97", st.frame_gen);
                line("Frame Gen", buf, short_number(s.rendered_fps) + " FPS rendered");
            }
        }
        if (st.vram_used || st.ram_used) {
            // The warning a memory row is there for: the driver has paged the host's memory off the card (a stall
            // when it is next touched), or the card's use is past its budget (paging is next).
            const bool paged_out = st.vram_paged_out >= kPagedOutNamed, over = st.vram_over_budget > 0;
            section("MEMORY", paged_out ? "EVICTED" : over ? "OVER BUDGET" : "", kWarn);
            // GB and MB on screen are the binary ones (1024s), as games and drivers print them.
            constexpr double kGiB = 1024.0 * 1024.0 * 1024.0, kMiB = 1024.0 * 1024.0;
            const std::pair<uint64_t, HudColour> parts[] = {{st.vram_textures, kMemTextures},
                                                            {st.vram_targets, kMemTargets},
                                                            {st.vram_buffers, kMemBuffers},
                                                            {st.vram_host, kMemHost}};
            const uint64_t held = st.vram_textures + st.vram_targets + st.vram_buffers + st.vram_host;
            if (st.vram_used && st.vram_budget) {
                // One bar against the budget: the host's memory by what it is for, then what else the driver counts.
                const int base = y + px(15), bx = ix + label_w, bw = iw - label_w - px(122);
                rect(bx, y + px(8), bw, px(6), kTrack);
                auto to_px = [&](uint64_t bytes) {
                    return int(std::lround(double(bw) * std::min(1.0, double(bytes) / double(st.vram_budget))));
                };
                uint64_t upto = 0;
                for (const auto& [bytes, colour] : parts) {
                    rect(bx + to_px(upto), y + px(8), to_px(upto + bytes) - to_px(upto), px(6), colour);
                    upto += bytes;
                }
                if (st.vram_used > upto)
                    rect(bx + to_px(upto), y + px(8), to_px(st.vram_used) - to_px(upto), px(6),
                         held ? kMemOther : kAccent);
                text(ix, base, Label, "VRAM", kLabel);
                std::snprintf(buf, sizeof buf, "%.2f / %.1f", double(st.vram_used) / kGiB,
                              double(st.vram_budget) / kGiB);
                amount(base, buf, " GB", over ? kWarn : kText);
                y += row;
            } else if (st.vram_used) {
                std::snprintf(buf, sizeof buf, "%.2f", double(st.vram_used) / kGiB);
                sized("VRAM", buf, " GB");
            }
            if (held) {
                // The bar's key, two to a row: a chip of the colour, the name, and gibibytes.
                const char* names[] = {"Textures", "Render Targets", "Buffers", "RHI"};
                const int cell = (iw - px(24)) / 2, chip = px(8), key_row = px(19);
                for (int i = 0; i < 4; ++i) {
                    const int cx = ix + (i % 2) * (cell + px(24)), base = y + (i / 2) * key_row + px(13);
                    rect(cx, base - chip, chip, chip, parts[i].second);
                    text(cx + chip + px(8), base, Label, names[i], kLabel);
                    std::snprintf(buf, sizeof buf, "%.2f", double(parts[i].first) / kGiB);
                    text(cx + cell, base, Value, buf, kText, R);
                }
                y += 2 * key_row + px(4);
            }
            if (paged_out) {
                std::snprintf(buf, sizeof buf, "%.0f", double(st.vram_paged_out) / kMiB);
                sized("Evicted", buf, " MB", kWarn);
            } else if (over) {
                std::snprintf(buf, sizeof buf, "%.0f", double(st.vram_over_budget) / kMiB);
                sized("Over budget", buf, " MB", kWarn);
            }
            if (st.ram_used) {
                std::snprintf(buf, sizeof buf, "%.1f", double(st.ram_used) / kGiB);
                sized("RAM", buf, " GB");
            }
        }
        section("RENDERER");
        line("Draw Calls", grouped(uint64_t(std::lround(s.draws))),
             grouped(uint64_t(std::lround(s.lists))) + " command lists");
        line("Dispatches", grouped(uint64_t(std::lround(s.dispatches))));
        if (st.pipelines != PerfHudStats::kUnknown) {
            const uint64_t fresh = uint64_t(std::lround(s.pipelines_per_s));
            line("Shaders", grouped(st.pipelines), fresh ? grouped(fresh) + " compiled/s" : std::string(),
                 kWarn); // a shader compiled while the game runs is a hitch
        }
        if (st.compiling)
            line("Building", grouped(st.compiling), "shaders in progress", kWarn);
        if (st.io_bytes != PerfHudStats::kUnknown) {
            std::snprintf(buf, sizeof buf, "%.1f", double(s.io_mb_per_s));
            line("Streaming", buf, {}, kDim, " MB/s");
        }
    }

    if (level != PerfHudLevel::Fps) {
        // The footer: what machine and mode this is (a screenshot of the HUD should say), as far as it fits beside
        // the frame number (drawn every frame: frame_number()).
        std::string id;
        const int room = iw - text_width(Caps, "FRAME 000000", caps_track) - px(16);
        auto add = [&](std::string_view part) {
            if (part.empty())
                return;
            const std::string longer = id + (id.empty() ? "" : " \xc2\xb7 ") + upper(part);
            if (text_width(Caps, longer, caps_track) <= room)
                id = longer;
        };
        add(st.adapter);
        if (level == PerfHudLevel::Full) {
            add(st.driver);
        } else {
            add(st.upscaler);
            if (st.output_w && st.output_h) {
                std::snprintf(buf, sizeof buf, "%u \xc3\x97 %u", st.output_w, st.output_h);
                add(buf);
            }
        }
        rect(ix, y + px(2), iw, hair, kRule);
        text(ix, y + px(20), Caps, id, kDim, Align::Left, caps_track);
        frame_right_ = right;
        frame_baseline_ = y + px(20);
        y += px(22);
    }

    const int panel_h = y + pad - y0 - px(4);
    if (x0 + panel_w + px(8) > int(width) || y0 + panel_h + px(8) > int(height)) {
        quads_.clear(); // the picture cannot hold this level
        graph_w_ = frame_right_ = 0;
        return;
    }
    auto place = [&](size_t i, int x, int yy, int w, int h, HudColour c) {
        PerfHudQuad& q = quads_[panel_at + i];
        q = {};
        q.x = int16_t(x), q.y = int16_t(yy), q.w = uint16_t(w), q.h = uint16_t(h);
        q.r = c.r, q.g = c.g, q.b = c.b, q.a = c.a;
    };
    place(0, x0, y0, panel_w, panel_h, kPanel);
    place(1, x0, y0, panel_w, hair, kHair);
    place(2, x0, y0 + panel_h - hair, panel_w, hair, kHair);
    place(3, x0, y0 + hair, hair, panel_h - 2 * hair, kHair);
    place(4, x0 + panel_w - hair, y0 + hair, hair, panel_h - 2 * hair, kHair);

    // Laid out from the top left; another corner is that moved, with the places of what is drawn every frame.
    const bool at_right = corner_ == PerfHudCorner::TopRight || corner_ == PerfHudCorner::BottomRight,
               at_bottom = corner_ == PerfHudCorner::BottomLeft || corner_ == PerfHudCorner::BottomRight;
    const int dx = at_right ? int(width) - panel_w - 2 * x0 : 0, dy = at_bottom ? int(height) - panel_h - 2 * y0 : 0;
    if (dx || dy) {
        auto move = [&](PerfHudQuad& q) { q.x = int16_t(q.x + dx), q.y = int16_t(q.y + dy); };
        std::for_each(quads_.begin() + std::ptrdiff_t(panel_at), quads_.end(), move);
        std::for_each(guides_.begin(), guides_.end(), move);
        graph_x_ += dx, graph_y_ += dy;
        if (frame_right_)
            frame_right_ += dx, frame_baseline_ += dy;
    }
}

// The frame-time graph: time runs along x over kWindowNs, and each column is the longest frame that overlaps its
// slice of time, so a stall is as wide as it lasted. Slices are fixed in time (slice i covers [i, i + 1) slice
// lengths of the clock): the graph scrolls by whole columns and none of them shimmers. The columns are kept as frames
// come (columns_add), so a frame costs the columns it covers and drawing costs the columns shown, whatever the rate.
void PerfHud::columns_advance(uint64_t slice_index) {
    const uint64_t n = columns_.size();
    if (slice_index <= column_newest_)
        return;
    if (slice_index - column_newest_ >= n)
        std::fill(columns_.begin(), columns_.end(), 0u);
    else
        for (uint64_t i = column_newest_ + 1; i <= slice_index; ++i)
            columns_[i % n] = 0;
    column_newest_ = slice_index;
}

void PerfHud::columns_add(const Frame& f) {
    const uint64_t n = columns_.size(), last = (f.end_ns - 1) / column_slice_ns_;
    columns_advance(last);
    if (last < column_newest_ + 1 - std::min(n, column_newest_ + 1))
        return; // older than the ring holds
    const uint64_t oldest = column_newest_ + 1 - std::min(n, column_newest_ + 1);
    for (uint64_t i = std::max((f.end_ns - f.ns) / column_slice_ns_, oldest); i <= last; ++i)
        columns_[i % n] = std::max(columns_[i % n], f.ns / f.presented);
}

// The ring for a new layout, from the frames the window still holds.
void PerfHud::columns_reset(size_t columns, uint64_t slice_ns) {
    columns_.assign(columns, 0);
    column_slice_ns_ = slice_ns;
    column_newest_ = last_ns_ ? (last_ns_ - 1) / slice_ns : 0;
    for (uint32_t i = 0; i < count_; ++i) {
        const Frame& f = frames_[(head_ + kFrames - 1 - i) % kFrames];
        if (last_ns_ - f.end_ns >= kWindowNs)
            break;
        columns_add(f);
    }
}

void PerfHud::graph() {
    const size_t n = columns_.size();
    const uint64_t full_ns = uint64_t(double(shown_.ceiling_ms > 0 ? shown_.ceiling_ms : kCeilings[2]) * 1e6);
    // Rows per nanosecond in 32.32 fixed point (at most 4.3 s times 2^32 rows over a third of a frame: 64 bits hold
    // it).
    const uint64_t rows_q32 = (uint64_t(graph_h_) << 32) / std::max<uint64_t>(full_ns, 1);
    // A frame this long is drawn amber, and red (kSlowFrame, kVerySlowFrame of the window's median).
    const double median_ns = double(shown_.p50_ms) * 1e6;
    const uint32_t slow = median_ns > 0 ? uint32_t(std::min(median_ns * kSlowFrame, 4.2e9)) : UINT32_MAX,
                   very_slow = median_ns > 0 ? uint32_t(std::min(median_ns * kVerySlowFrame, 4.2e9)) : UINT32_MAX;
    const int bottom = graph_y_ + graph_h_, cap = std::max(1, px(1.5f));
    rect(graph_x_, graph_y_, graph_w_, graph_h_, kPlot);
    // Two rectangles a column, the translucent body under its bright cap, written in place: this runs every frame.
    const size_t base = quads_.size();
    quads_.resize(base + 2 * n);
    PerfHudQuad* out = quads_.data() + base;
    const size_t shown = size_t(std::min<uint64_t>(n, column_newest_ + 1));
    size_t slot = size_t(column_newest_ % n);
    int x = graph_x_ + int(n - 1) * graph_bar_;
    for (size_t i = 0; i < shown;
         ++i, x -= graph_bar_, slot = slot ? slot - 1 : n - 1) { // from the newest, at the right
        const uint32_t ns = columns_[slot];
        if (!ns)
            continue;
        const int h = std::clamp(int((uint64_t(ns) * rows_q32 + (1ull << 31)) >> 32), 1, graph_h_);
        const HudColour c = ns > very_slow ? kBad : ns > slow ? kWarn : kAccent;
        PerfHudQuad q;
        q.x = int16_t(x);
        q.y = int16_t(bottom - h);
        q.w = uint16_t(graph_bar_);
        q.h = uint16_t(h);
        q.r = c.r, q.g = c.g, q.b = c.b, q.a = kBarBodyAlpha;
        out[0] = q;
        q.h = uint16_t(std::min(cap, h));
        q.a = c.a;
        out[1] = q;
        out += 2;
    }
    quads_.resize(size_t(out - quads_.data()));
    quads_.insert(quads_.end(), guides_.begin(), guides_.end());
}

void PerfHud::frame_number() {
    // "FRAME 021650": six figures, more when the run is that long.
    char buf[40] = "FRAME ";
    char digits[24];
    int n = 0;
    for (uint64_t v = latest_.frame; v || n < 6; v /= 10)
        digits[n++] = char('0' + v % 10);
    size_t at = 6;
    while (n)
        buf[at++] = digits[--n];
    const int track = int(std::lround(11.0 * 0.09 * 64.0 * double(atlas_->scale_milli) / 1000.0));
    text(frame_right_, frame_baseline_, HudFont::Caps, std::string_view(buf, at), kDim, Align::Right, track);
}

} // namespace host::gfx
