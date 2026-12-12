#pragma once

// What a normal run log needs to tell a black screen apart from a black picture (issue #3: 4K fullscreen stayed black
// while 13,609 presents succeeded): the window SDL gave (driver, fullscreen, screen), each swapchain, the times vkx
// stops handing frames to the display, and a sparse sample of the picture it hands over. Pure helpers, no device.

#include <vulkan/vulkan.h>

#include <cstddef>
#include <cstdint>
#include <string>

namespace host::gfx {

// "fifo", "mailbox", "immediate", "fifo_relaxed", "fifo_latest_ready" or "other".
const char* present_mode_name(VkPresentModeKHR mode) noexcept;

// The SDL window flags a black screen can come from, comma-separated ("fullscreen,occluded"), or "none".
std::string window_flag_names(uint64_t sdl_window_flags);

// A name from SDL (a screen's) fit for a quoted log field: quotes become ', control characters ?, at most 64 bytes.
std::string quoted_field(const char* text);

// The frames vkx accepted but did not hand to the display, and why: a line when skipping starts, one when it ends.
enum class PresentSkip : uint8_t {
    none,
    hidden_window,  // SDL says hidden, minimized or occluded: the image is acquired and released, never presented
    untransferable, // the picture cannot be copied to the swapchain (format or colour space): recreate pending
    zero_surface,   // the surface reports a zero size (minimized on some systems): no swapchain image at all
};
const char* present_skip_name(PresentSkip why) noexcept;

class PresentSkipLog {
  public:
    struct Change {
        bool started = false;           // this present is the first skipped (for `reason`)
        bool ended = false;             // the run of skipped presents before this one ended
        PresentSkip reason = PresentSkip::none;
        PresentSkip ended_reason = PresentSkip::none;
        uint64_t ended_count = 0; // presents skipped in the run that ended
    };
    // One call per accepted present: none when it reached the display.
    Change note(PresentSkip why) noexcept;
    PresentSkip current() const noexcept { return current_; }
    uint64_t running() const noexcept { return count_; }

  private:
    PresentSkip current_ = PresentSkip::none;
    uint64_t count_ = 0;
};

// The picture sample: a grid of single texels copied from the composed picture (the present ring image) once in a
// while, then classified on the CPU when the display slot comes round again.
constexpr uint32_t kPictureSampleGrid = 8;
constexpr uint32_t kPictureSamples = kPictureSampleGrid * kPictureSampleGrid;
constexpr uint32_t kPictureSampleMaxTexelBytes = 8;
constexpr uint32_t kPictureSampleBytes = kPictureSamples * kPictureSampleMaxTexelBytes;
// Every this many accepted presents (about once a second at 60 fps), starting with the first.
constexpr uint64_t kPictureSampleEvery = 60;

inline bool picture_sample_due(uint64_t accepted_presents) noexcept {
    return accepted_presents > 0 && (accepted_presents - 1) % kPictureSampleEvery == 0;
}

// Bytes of one texel for the formats the sampler reads (0: not sampled).
uint32_t picture_sample_texel_bytes(VkFormat format) noexcept;

// The grid's copy regions into a buffer at `buffer_offset`, texels tightly packed in row-major order. Returns how many
// were written (kPictureSamples, or 0 for an empty image or a format the sampler does not read).
uint32_t picture_sample_regions(uint32_t width, uint32_t height, VkFormat format, VkDeviceSize buffer_offset,
                                VkBufferImageCopy (&out)[kPictureSamples]) noexcept;

struct PictureSample {
    bool read = false;     // the format was understood
    uint32_t lit = 0;      // samples whose colour channels are not all zero (alpha ignored)
    float max_value = 0;   // the largest colour channel seen: 0..1 for UNORM, linear value for FP16
    float mean_value = 0;  // the mean of each sample's largest channel
};
PictureSample classify_picture_sample(const void* texels, uint32_t count, VkFormat format) noexcept;

} // namespace host::gfx
