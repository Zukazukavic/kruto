#pragma once

#include <time.h>

#include <atomic>
#include <cstdint>
#include <memory>
#include <vector>

#include "gfx/fence_wait.h"
#include "gfx/rt_manager.h"
#include "gfx/vk_backend.h"
#include "os/clock.h"

namespace host::gfx::vk_submit_detail {

inline constexpr int32_t kDxgiErrorDeviceRemoved = static_cast<int32_t>(0x887A0005u);
inline constexpr int32_t kDxgiErrorInvalidCall = static_cast<int32_t>(0x887A0001u);

inline uint64_t now_monotonic_ns() noexcept {
    return os::mono_ns();
}

// Ordered submit-path memory notification delivery (unmap/change callbacks + submit bookkeeping).
// Uses GpuMemory::drain_submit_notifications() once exposed by Track 5, falling back to drain_notifications().
template <typename GpuMemoryT> inline void drain_submit_memory_notifications(GpuMemoryT& gpu_memory) {
    if constexpr (requires { gpu_memory.drain_submit_notifications(); }) {
        gpu_memory.drain_submit_notifications();
    } else {
        gpu_memory.drain_notifications();
    }
}

// Off-submit VRAM residency maintenance (budget polling, release_empty(), trimming, reclaim_completed()).
// Runs on gfx_completion (and wait_idle) off the critical submit path once GpuMemory::maintain_residency() is exposed.
template <typename GpuMemoryT> inline void maintain_off_submit_memory_residency(GpuMemoryT& gpu_memory) {
    if constexpr (requires { gpu_memory.maintain_residency(); }) {
        gpu_memory.maintain_residency();
    } else {
        (void)gpu_memory;
    }
}

// Classifies pending direct image uploads (`enqueue_seq <= du_cutoff`) against sorted unique parked Execute cutoffs
// (`< du_cutoff`) in O(N log P) time instead of O(P * N^2):
//   0 = move to current batch's `direct_uploads`
//   1 = keep only for parked Execute (covered by a newer upload past a parked cutoff)
//   2 = clone into current batch's `direct_uploads` AND keep for parked Execute / later restoration
//   3 = `enqueue_seq > du_cutoff` (leave untouched for future Executes)
void classify_pending_direct_uploads(const vk_detail::PendingDirectImageUpload* uploads, size_t count,
                                     uint64_t du_cutoff, const uint64_t* sorted_parked_cutoffs,
                                     size_t parked_cutoff_count, std::vector<uint8_t>& out_actions);

inline VkImageMemoryBarrier2 layout_barrier(VkImage image, VkImageAspectFlags aspect, VkImageLayout from,
                                            VkImageLayout to, VkPipelineStageFlags2 ss, VkAccessFlags2 sa,
                                            VkPipelineStageFlags2 ds, VkAccessFlags2 da,
                                            uint32_t mips = VK_REMAINING_MIP_LEVELS,
                                            uint32_t layers = VK_REMAINING_ARRAY_LAYERS) {
    VkImageMemoryBarrier2 b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2};
    b.srcStageMask = ss;
    b.srcAccessMask = sa;
    b.dstStageMask = ds;
    b.dstAccessMask = da;
    b.oldLayout = from;
    b.newLayout = to;
    b.image = image;
    b.subresourceRange = {aspect, 0, mips, 0, layers};
    return b;
}

inline void add_semaphore_wait(std::vector<VkSemaphoreSubmitInfo>& waits, const VkSemaphoreSubmitInfo& w) {
    if (!w.semaphore)
        return;
    for (VkSemaphoreSubmitInfo& existing : waits) {
        if (existing.semaphore == w.semaphore) {
            if (w.value > existing.value)
                existing.value = w.value;
            existing.stageMask |= w.stageMask;
            return;
        }
    }
    waits.push_back(w);
}

[[nodiscard]] inline uint64_t publish_fence_locked(FenceWord* fence, uint64_t value, const std::atomic<bool>& lost) {
    return fence_wake_table().publish_deferred(fence, lost.load(std::memory_order_acquire) ? UINT64_MAX : value);
}

[[nodiscard]] inline uint64_t publish_fence_locked(const std::shared_ptr<FenceState>& fence, uint64_t value,
                                                   const std::atomic<bool>& lost) {
    if (fence && fence->word)
        return publish_fence_locked(fence->word, value, lost);
    return 0;
}

struct FixupRecBreakdown {
    uint64_t cb_ns = 0;
    uint64_t range_ns = 0;
    uint64_t init_ns = 0;
    uint64_t detile_ns = 0;
    uint64_t rebind_ns = 0;
    uint64_t end_ns = 0;
    uint32_t rebind_count = 0;
    uint32_t init_count = 0;
};
extern thread_local FixupRecBreakdown tls_fixup_rec_breakdown;
extern thread_local RtManager::AdmitTimings tls_rt_admit_timings;

} // namespace host::gfx::vk_submit_detail

namespace host::gfx {

// Ordered queue-submission commit seam shared by execute(), present(), and run_now().
//
// Invariant: for every queue `vk_q`, timeline serial assignment (`vk_submitted_`), Submitter FIFO posting,
// frontier publication (`q_submitted_[vk_q]`), and retirement registration (`completion_.register_retire`)
// occur in one strictly matched order under the queue ordering lock (`q0_submit_mutex_` when `vk_q == 0`;
// `submit_worker_thread_` is the sole producer for `vk_q > 0`), and `finish_and_unlock()` ALWAYS releases
// `q0_submit_mutex_` before any wait on Submitter or GPU completion.
//
// Lock ordering: `q0_submit_mutex_` -> `fault_sync_mutex_` (leaf) and `q0_submit_mutex_` -> `completion_.mutex`.
class VkDeviceContext::QueueCommit {
  public:
    QueueCommit(VkDeviceContext& ctx, uint32_t vk_q, uint64_t* lock_wait_ns = nullptr);
    ~QueueCommit();
    QueueCommit(const QueueCommit&) = delete;
    QueueCommit& operator=(const QueueCommit&) = delete;

    uint32_t vk_queue() const noexcept { return vk_q_; }
    uint64_t vk_serial() const noexcept { return vk_serial_; }
    uint64_t allocate_ticket() noexcept { return ctx_.enqueued_serial_.fetch_add(1, std::memory_order_acq_rel) + 1; }

    template <typename PostFn>
    void post_and_publish(PostFn&& post_fn, const std::pair<uint64_t, uint64_t>* card_writes = nullptr,
                          size_t card_write_count = 0, bool track_run_now = false);
    void finish_and_unlock(Retire&& entry);
    void finish_pair_and_unlock(Retire&& first, uint64_t first_serial, Retire&& second, uint64_t second_serial);

  private:
    VkDeviceContext& ctx_;
    uint32_t vk_q_ = 0;
    std::unique_lock<std::mutex> q0_lock_;
    uint64_t vk_serial_ = 0;
};

template <typename PostFn>
void VkDeviceContext::QueueCommit::post_and_publish(PostFn&& post_fn, const std::pair<uint64_t, uint64_t>* card_writes,
                                                    size_t card_write_count, bool track_run_now) {
    auto publish = [&] {
        std::lock_guard<std::mutex> flk(ctx_.fault_sync_mutex_);
        if (track_run_now)
            ctx_.active_run_now_.fetch_add(1, std::memory_order_acq_rel);
        post_fn();
        ctx_.q_submitted_[vk_q_].store(vk_serial_, std::memory_order_release);
    };
    if (card_writes && card_write_count)
        ctx_.gpu_memory_.card_writes(card_writes, card_write_count, publish);
    else
        publish();
}

} // namespace host::gfx
