// The run-log diagnostics of a black screen (present_diag.h), without a device: names, the skipped-present runs, the
// picture sample's grid and its verdict for each format the ring can hold.
#include <SDL3/SDL_video.h>

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>

#include "gfx/present_diag.h"

using namespace host::gfx;

namespace {
int failures = 0;
void check(bool ok, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "FAIL: %s\n", what);
        ++failures;
    }
}
bool near(float a, float b) { return std::fabs(a - b) < 1e-4f; }
} // namespace

int main() {
    // Names.
    check(std::strcmp(present_mode_name(VK_PRESENT_MODE_FIFO_KHR), "fifo") == 0, "fifo");
    check(std::strcmp(present_mode_name(VK_PRESENT_MODE_MAILBOX_KHR), "mailbox") == 0, "mailbox");
    check(std::strcmp(present_mode_name(VK_PRESENT_MODE_IMMEDIATE_KHR), "immediate") == 0, "immediate");
    check(std::strcmp(present_mode_name(VK_PRESENT_MODE_FIFO_LATEST_READY_KHR), "fifo_latest_ready") == 0,
          "fifo_latest_ready");
    check(std::strcmp(present_mode_name(VkPresentModeKHR(0x7fff)), "other") == 0, "unknown mode");
    check(window_flag_names(0) == "none", "no flags");
    check(window_flag_names(SDL_WINDOW_FULLSCREEN | SDL_WINDOW_OCCLUDED | SDL_WINDOW_VULKAN) == "fullscreen,occluded",
          "fullscreen and occluded, other flags left out");
    check(window_flag_names(SDL_WINDOW_HIDDEN | SDL_WINDOW_MINIMIZED | SDL_WINDOW_INPUT_FOCUS) ==
              "hidden,minimized,focus",
          "hidden, minimized, focus");

    // Screen names go in quoted fields: X11's carry a quote of their own.
    check(quoted_field("Virtual-0 169093200\"") == "Virtual-0 169093200'", "a quote in the name");
    check(quoted_field("DP-1\n\t") == "DP-1??", "control characters");
    check(quoted_field(nullptr).empty(), "no name");
    check(quoted_field(std::string(100, 'x').c_str()).size() == 64, "at most 64 bytes");

    // Skipped presents: one line where a run starts, one where it ends with its length.
    {
        PresentSkipLog log;
        PresentSkipLog::Change c = log.note(PresentSkip::none);
        check(!c.started && !c.ended, "presented frames say nothing");
        c = log.note(PresentSkip::hidden_window);
        check(c.started && !c.ended && c.reason == PresentSkip::hidden_window, "a hidden window starts a run");
        for (int i = 0; i < 4; ++i) {
            c = log.note(PresentSkip::hidden_window);
            check(!c.started && !c.ended, "a run in progress says nothing");
        }
        check(log.running() == 5 && log.current() == PresentSkip::hidden_window, "five frames skipped so far");
        c = log.note(PresentSkip::untransferable);
        check(c.ended && c.ended_reason == PresentSkip::hidden_window && c.ended_count == 5 && c.started &&
                  c.reason == PresentSkip::untransferable,
              "another reason ends the run and starts its own");
        c = log.note(PresentSkip::none);
        check(c.ended && !c.started && c.ended_reason == PresentSkip::untransferable && c.ended_count == 1,
              "a presented frame ends the run");
        c = log.note(PresentSkip::zero_surface);
        check(c.started && std::strcmp(present_skip_name(c.reason), "zero_surface") == 0, "zero surface");
    }

    // The sample schedule: the first accepted frame, then one in every kPictureSampleEvery.
    check(!picture_sample_due(0), "nothing before the first frame");
    check(picture_sample_due(1), "the first frame");
    check(!picture_sample_due(2) && !picture_sample_due(kPictureSampleEvery), "not in between");
    check(picture_sample_due(kPictureSampleEvery + 1) && picture_sample_due(2 * kPictureSampleEvery + 1),
          "then every kPictureSampleEvery");

    // The grid: cell centres, tightly packed texels, inside the image whatever its size.
    {
        VkBufferImageCopy r[kPictureSamples];
        check(picture_sample_regions(3840, 2160, VK_FORMAT_R8G8B8A8_UNORM, 512, r) == kPictureSamples, "64 regions");
        check(r[0].imageOffset.x == 240 && r[0].imageOffset.y == 135, "first cell centre at 4K");
        check(r[kPictureSamples - 1].imageOffset.x == 3600 && r[kPictureSamples - 1].imageOffset.y == 2025,
              "last cell centre at 4K");
        check(r[0].bufferOffset == 512 && r[1].bufferOffset == 516 && r[63].bufferOffset == 512 + 63 * 4,
              "texels packed from the slot's offset");
        bool one_texel = true;
        for (const auto& x : r)
            one_texel &= x.imageExtent.width == 1 && x.imageExtent.height == 1 && x.imageExtent.depth == 1 &&
                         x.bufferRowLength == 0 && x.imageSubresource.aspectMask == VK_IMAGE_ASPECT_COLOR_BIT;
        check(one_texel, "single-texel regions of the colour aspect");
        check(picture_sample_regions(1, 1, VK_FORMAT_B8G8R8A8_UNORM, 0, r) == kPictureSamples &&
                  r[63].imageOffset.x == 0 && r[63].imageOffset.y == 0,
              "a 1x1 image samples its only texel");
        check(picture_sample_regions(3, 2, VK_FORMAT_R16G16B16A16_SFLOAT, 0, r) == kPictureSamples &&
                  r[63].imageOffset.x <= 2 && r[63].imageOffset.y <= 1 && r[1].bufferOffset == 8,
              "a small FP16 image stays inside and packs 8-byte texels");
        check(picture_sample_regions(0, 2160, VK_FORMAT_R8G8B8A8_UNORM, 0, r) == 0, "an empty image is not sampled");
        check(picture_sample_regions(64, 64, VK_FORMAT_D32_SFLOAT, 0, r) == 0, "a format it cannot read");
        check(kPictureSampleBytes >= kPictureSamples * picture_sample_texel_bytes(VK_FORMAT_R16G16B16A16_SFLOAT),
              "the slot holds the widest texels");
    }

    // The verdict: colour only, alpha ignored, for every format the ring holds.
    {
        uint8_t rgba[kPictureSamples * 4];
        for (uint32_t i = 0; i < kPictureSamples; ++i) {
            rgba[4 * i + 0] = rgba[4 * i + 1] = rgba[4 * i + 2] = 0;
            rgba[4 * i + 3] = 255;
        }
        PictureSample s = classify_picture_sample(rgba, kPictureSamples, VK_FORMAT_R8G8B8A8_UNORM);
        check(s.read && s.lit == 0 && s.max_value == 0.0f, "opaque black is black");
        rgba[4 * 5 + 2] = 255; // one texel's blue (red in BGRA)
        rgba[4 * 9 + 0] = 51;
        s = classify_picture_sample(rgba, kPictureSamples, VK_FORMAT_B8G8R8A8_SRGB);
        check(s.lit == 2 && near(s.max_value, 1.0f) && near(s.mean_value, (1.0f + 0.2f) / 64), "two lit texels");

        uint32_t a2[kPictureSamples];
        for (auto& v : a2)
            v = 0xc0000000u; // alpha only
        s = classify_picture_sample(a2, kPictureSamples, VK_FORMAT_A2B10G10R10_UNORM_PACK32);
        check(s.read && s.lit == 0, "10-bit alpha alone is black");
        a2[0] |= 0x3ffu << 20;
        s = classify_picture_sample(a2, kPictureSamples, VK_FORMAT_A2R10G10B10_UNORM_PACK32);
        check(s.lit == 1 && near(s.max_value, 1.0f), "a 10-bit channel at full scale");

        uint16_t h[kPictureSamples * 4] = {};
        for (uint32_t i = 0; i < kPictureSamples; ++i)
            h[4 * i + 3] = 0x3c00; // alpha 1.0
        h[0] = 0x8000;             // -0
        h[4] = 0xbc00;             // -1: no light
        h[9] = 0x7e00;             // NaN: no light
        s = classify_picture_sample(h, kPictureSamples, VK_FORMAT_R16G16B16A16_SFLOAT);
        check(s.read && s.lit == 0, "FP16 alpha, negative, -0 and NaN are black");
        h[8] = 0x4400; // 4.0 (HDR above white)
        h[13] = 0x0001; // the smallest subnormal
        s = classify_picture_sample(h, kPictureSamples, VK_FORMAT_R16G16B16A16_SFLOAT);
        check(s.lit == 2 && near(s.max_value, 4.0f), "FP16 values above 1 and subnormals are lit");

        check(!classify_picture_sample(rgba, kPictureSamples, VK_FORMAT_D32_SFLOAT).read, "unknown format");
        check(!classify_picture_sample(nullptr, kPictureSamples, VK_FORMAT_R8G8B8A8_UNORM).read, "no data");
    }

    if (failures)
        return 1;
    std::puts("present_diag_test: ok");
    return 0;
}
