#pragma once

// The performance HUD on the card: PerfHud's rectangles (perf_hud.h) drawn over a picture in one instanced draw,
// blended, with the glyphs' coverage fetched texel for pixel from the HUD's atlas. The HUD's colours are sRGB; the
// program turns them into what the target holds, so the HUD reads the same on an SDR and an HDR10 swapchain.

#include <cstdint>
#include <span>
#include <vector>

#include <vulkan/vulkan.h>

#include "perf_hud.h"

namespace host::gfx {

class VkDeviceContext;

// What a target's values are (perf_hud.frag).
enum class PerfHudEncoding : uint32_t {
    Srgb = 0,   // sRGB-encoded values in a UNORM format: the HUD's colours as they are
    Pq = 1,     // HDR10: BT.2020 primaries, ST 2084, the HUD's white at paper white
    Linear = 2, // linear values (an _SRGB format, which encodes on write, or scRGB)
};
struct PerfHudTarget {
    VkImage image = VK_NULL_HANDLE;
    VkFormat format = VK_FORMAT_UNDEFINED;
    uint32_t width = 0, height = 0;
    PerfHudEncoding encoding = PerfHudEncoding::Srgb;
    float white = 1.0f; // perf_hud.frag's `white`
};
// The encoding of a swapchain's images, and the scale of the HUD's white for a display's paper white.
PerfHudTarget perf_hud_target(VkImage image, VkFormat format, VkColorSpaceKHR colour_space, uint32_t width,
                              uint32_t height, float paper_white_nits);

class PerfHudDraw {
  public:
    static constexpr uint32_t kSlots = 12; // VkDeviceContext::kMaxPresentRingSlots (keyed 1:1 by output ring slot)

    // Takes one present's quads into `slot`'s buffer, whose last use has finished. False: nothing to draw.
    bool prepare(VkDeviceContext& ctx, uint32_t slot, std::span<const PerfHudQuad> quads, const HudAtlas& atlas);
    // Records the draw of `slot`'s quads over `target`, which is in TRANSFER_DST_OPTIMAL after a transfer write and
    // is left so. The target's image needs COLOR_ATTACHMENT usage.
    void record(VkDeviceContext& ctx, VkCommandBuffer cmd, const PerfHudTarget& target, uint32_t slot);
    // The targets' images are going (a new swapchain): the views of them with it. No command buffer that draws to
    // them may still be running.
    void drop_views(VkDevice device);
    void destroy(VkDeviceContext& ctx);

  private:
    struct Buffer {
        VkBuffer buffer = VK_NULL_HANDLE;
        VkDeviceMemory memory = VK_NULL_HANDLE;
        void* mapped = nullptr;
        VkDeviceSize size = 0;
    };
    struct Atlas {
        const HudAtlas* source = nullptr;
        VkImage image = VK_NULL_HANDLE;
        VkDeviceMemory memory = VK_NULL_HANDLE;
        VkImageView view = VK_NULL_HANDLE;
        Buffer staging;
        bool uploaded = false;
    };
    struct Prepared {
        uint32_t quads = 0;
        Atlas* atlas = nullptr;
        VkRect2D area{}; // the quads' bounds
    };

    bool create_layout(VkDeviceContext& ctx);
    VkPipeline pipeline(VkDeviceContext& ctx, VkFormat format);
    Atlas* atlas(VkDeviceContext& ctx, const HudAtlas& source);
    VkImageView view(VkDeviceContext& ctx, const PerfHudTarget& target);
    bool ensure(VkDeviceContext& ctx, Buffer& b, VkDeviceSize bytes, VkBufferUsageFlags usage);
    void fail(const char* operation, int code);

    bool failed_ = false; // said once; nothing is drawn after
    VkDescriptorSetLayout set_layout_ = VK_NULL_HANDLE;
    VkPipelineLayout layout_ = VK_NULL_HANDLE;
    std::vector<std::pair<VkFormat, VkPipeline>> pipelines_;
    std::vector<std::pair<VkImage, VkImageView>> views_;
    Atlas atlases_[4];
    Buffer instances_[kSlots];
    Prepared prepared_[kSlots];
};

} // namespace host::gfx
