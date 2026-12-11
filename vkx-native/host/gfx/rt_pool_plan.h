#pragma once

// Host-side VRAM layout planner for RAGE's pooled render targets and buffers.
//
// Two pooled items with disjoint declared [first_phase, last_phase] lifetimes may share bytes in
// the same Vulkan memory-type group, using real Vulkan VkMemoryRequirements (size, alignment,
// memoryTypeBits, requiresDedicatedAllocation) and respecting VkPhysicalDeviceLimits::bufferImageGranularity
// for mixed buffer+image groups and 4 KiB RangeTable congruence for pooled buffers.

#include <cstdint>
#include <span>
#include <vector>

namespace host::gfx {

struct RtPlanInput {
    uint64_t id = 0;
    bool is_buffer = false;
    bool has_lifetime = false;
    uint32_t first_phase = 0;
    uint32_t last_phase = 0;
    uint64_t size = 0;
    uint64_t alignment = 1;
    uint32_t memory_type_bits = 0;
    bool requires_dedicated = false;
};

struct RtPlanPlacement {
    size_t input_index = 0;
    uint64_t offset = 0;
    uint64_t size = 0;
    uint32_t group_index = UINT32_MAX; // UINT32_MAX when dedicated
    bool dedicated = false;
    bool shares_memory = false; // true iff another target in the same group overlaps this memory range
    std::vector<size_t> alias_input_indices;
};

struct RtPlanGroup {
    uint32_t group_index = 0;
    uint32_t memory_type_bits = 0;
    bool has_buffers = false;
    uint64_t planned_bytes = 0;
    uint64_t chromatic_peak_bytes = 0;
    uint32_t peak_phase = 0;
    uint64_t logical_sum_bytes = 0;
    const char* strategy = "";
    std::vector<size_t> input_indices;
};

struct RtPlanResult {
    std::vector<RtPlanGroup> groups;
    std::vector<RtPlanPlacement> placements; // 1:1 indexed with inputs
    uint64_t total_planned_bytes = 0;
    uint64_t aliased_heap_bytes = 0;
    uint64_t dedicated_bytes = 0;
    uint64_t logical_sum_bytes = 0;
    uint64_t chromatic_lower_bound_bytes = 0;
    uint32_t dedicated_count = 0;
    uint32_t aliased_image_count = 0;
    uint32_t non_aliased_image_count = 0;
    uint64_t total_shared_pairs = 0;
};

inline constexpr uint64_t rt_plan_align_up(uint64_t value, uint64_t alignment) noexcept {
    if (alignment <= 1)
        return value;
    const uint64_t rem = value % alignment;
    return rem == 0 ? value : (value + (alignment - rem));
}

inline constexpr uint64_t rt_plan_align_down(uint64_t value, uint64_t alignment) noexcept {
    if (alignment <= 1)
        return value;
    return value - (value % alignment);
}

// Vulkan 1.4 Memory Aliasing overlap test respecting bufferImageGranularity between linear
// (buffer) and non-linear (optimal image) resources.
inline constexpr bool rt_plan_ranges_conflict(uint64_t off_a, uint64_t size_a, bool is_buf_a, uint64_t off_b,
                                              uint64_t size_b, bool is_buf_b,
                                              uint64_t buffer_image_granularity) noexcept {
    if (size_a == 0 || size_b == 0)
        return false;
    uint64_t a0 = off_a;
    uint64_t a1 = off_a + size_a;
    uint64_t b0 = off_b;
    uint64_t b1 = off_b + size_b;
    if (is_buf_a != is_buf_b && buffer_image_granularity > 1) {
        a0 = rt_plan_align_down(a0, buffer_image_granularity);
        a1 = rt_plan_align_up(a1, buffer_image_granularity);
        b0 = rt_plan_align_down(b0, buffer_image_granularity);
        b1 = rt_plan_align_up(b1, buffer_image_granularity);
    }
    return a0 < b1 && b0 < a1;
}

inline constexpr uint64_t kRtPlanRangeTableAlign =
    4096u; // Design 5.13: pooled buffers publish to RangeTable (4 KiB congruence)

struct RtPlanPhaseRange {
    uint32_t first = 0;
    uint32_t last = 0;
};

// Describes a secondary frame-graph schedule (e.g. pause, UI, or loading frames) where scene
// phases before `entry_phase` are skipped while `active_ranges` continue executing repeatedly.
// Any target produced before `entry_phase` and still live at `entry_phase`
// (`first_phase < entry_phase && last_phase >= entry_phase`) retains its last full-frame contents
// across repeated executions of the sub-schedule and therefore cannot share memory with any target
// whose declared lifetime overlaps `active_ranges`.
struct RtPlanSubSchedule {
    uint32_t entry_phase = 0;
    std::span<const RtPlanPhaseRange> active_ranges{};
};

// Describes an async-compute overlap window where work executing in `[async_first, async_last]` on a compute
// queue is intended to overlap graphics work on the universal queue through `overlap_last`. Any target live
// during `[async_first, async_last]` must not share memory with any target active during `[async_first, overlap_last]`,
// preventing artificial planner-induced cross-queue memory aliasing between async compute and concurrent graphics.
struct RtPlanAsyncOverlapWindow {
    uint32_t async_first = 0;
    uint32_t async_last = 0;
    uint32_t overlap_last = 0;
};

// Plans non-sparse aliased placement for all committed targets in one pool commit.
// `device_local_type_mask` restricts memory-type group merging so a group never loses all
// DEVICE_LOCAL memory types when individual targets support one.
// `sub_schedules` supplies any secondary frame-graph schedules whose carried-in targets must not
// alias with targets active in those schedules.
// `async_windows` supplies async-compute / graphics overlap windows whose targets must not alias.
RtPlanResult plan_rt_pool(std::span<const RtPlanInput> inputs, uint64_t buffer_image_granularity = 1,
                          uint32_t device_local_type_mask = 0xFFFFFFFFu,
                          std::span<const RtPlanSubSchedule> sub_schedules = {},
                          std::span<const RtPlanAsyncOverlapWindow> async_windows = {});

// Independently verifies every placement invariant: alignment (including 4 KiB RangeTable
// congruence for buffers), group bounds, `shares_memory` set on both items of every overlapping
// pair, and that every pair with conflicting planned byte ranges (including bufferImageGranularity
// separation) has disjoint declared lifetimes across the primary frame, all `sub_schedules`, and `async_windows`.
bool verify_rt_pool_plan(std::span<const RtPlanInput> inputs, const RtPlanResult& plan,
                         uint64_t buffer_image_granularity, const char** out_reason = nullptr,
                         std::span<const RtPlanSubSchedule> sub_schedules = {},
                         std::span<const RtPlanAsyncOverlapWindow> async_windows = {}) noexcept;

} // namespace host::gfx
