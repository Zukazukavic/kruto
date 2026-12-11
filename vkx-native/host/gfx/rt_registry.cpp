#include "gfx/rt_registry.h"

#include "diag/diag.h"
#include "gfx/vk_backend.h"

#include <algorithm>
#include <cinttypes>
#include <cstdio>

namespace host::gfx {

namespace {

struct ActiveCreateScope {
    uint64_t guest_obj = 0;
    uint64_t expected_va = 0;
    uint32_t depth = 0;
};

struct ActiveCommitScope {
    uint32_t pool_index = 0;
    uint32_t depth = 0;
};

struct ActivePlacedAliasScope {
    uint64_t va = 0;
    uint64_t backing_bytes = 0;
    uint32_t depth = 0;
};

thread_local ActiveCreateScope g_tls_create_scope{};
thread_local ActiveCommitScope g_tls_commit_scope{};
thread_local ActivePlacedAliasScope g_tls_placed_alias_scope{};

} // namespace

RtActivePoolSnapshot::~RtActivePoolSnapshot() {
    for (RtPooledBuffer* pb : buffers)
        if (pb)
            pb->release();
    buffers.clear();
}

RtRegistry& rt_registry() noexcept {
    static RtRegistry instance;
    return instance;
}

void RtRegistry::teardown_active_pools(std::vector<RtActivePoolState>& torn_down) {
    for (RtActivePoolState& ps : torn_down) {
        if (ps.ctx && !ps.buffer_vas.empty()) {
            std::vector<std::pair<uint64_t, uint64_t>> ranges;
            ranges.reserve(ps.buffers.size());
            for (const RtPooledBuffer* pb : ps.buffers) {
                if (pb && pb->guest_va && pb->bytes)
                    ranges.emplace_back(pb->guest_va, pb->bytes);
            }
            ps.ctx->unregister_rt_pool_buffers(ps.buffer_vas, ranges);
        }
        for (RtPooledBuffer* pb : ps.buffers)
            if (pb)
                pb->release();
        ps.buffers.clear();
        ps.buffer_vas.clear();
        ps.group_backings.clear();
    }
    torn_down.clear();
}

void RtRegistry::publish_snapshots_locked() {
    auto snap = std::make_shared<RtActivePoolSnapshot>();
    snap->pool_ranges.reserve(pool_ranges_.size());
    for (const PoolRange& pr : pool_ranges_) {
        if (pr.base && pr.size) {
            const uint64_t end = (pr.size <= UINT64_MAX - pr.base) ? (pr.base + pr.size) : UINT64_MAX;
            snap->pool_ranges.emplace_back(pr.base, end);
        }
    }
    std::sort(snap->pool_ranges.begin(), snap->pool_ranges.end());
    for (const RtActivePoolState& ps : active_pools_) {
        for (RtPooledBuffer* pb : ps.buffers) {
            if (!pb)
                continue;
            pb->retain();
            snap->buffers.push_back(pb);
        }
    }
    std::sort(snap->buffers.begin(), snap->buffers.end(),
              [](const RtPooledBuffer* a, const RtPooledBuffer* b) { return a->guest_va < b->guest_va; });
    snap->buffers_by_bda = snap->buffers;
    std::sort(snap->buffers_by_bda.begin(), snap->buffers_by_bda.end(),
              [](const RtPooledBuffer* a, const RtPooledBuffer* b) { return a->device_address < b->device_address; });
    for (const RtPooledBuffer* pb : snap->buffers_by_bda) {
        if (!pb->device_address || !pb->bytes || !pb->backing)
            continue;
        snap->bda_min = std::min(snap->bda_min, pb->device_address);
        const uint64_t end =
            (pb->bytes <= UINT64_MAX - pb->device_address) ? (pb->device_address + pb->bytes) : UINT64_MAX;
        snap->bda_max = std::max(snap->bda_max, end);
    }
    const bool empty = snap->pool_ranges.empty() && snap->buffers.empty();
    const bool has_bufs = !snap->buffers.empty();
    const uint32_t range_count = uint32_t(snap->pool_ranges.size());
    uint64_t pmin = UINT64_MAX;
    uint64_t pmax = 0;
    for (const auto& [base, end] : snap->pool_ranges) {
        if (base < pmin)
            pmin = base;
        if (end > pmax)
            pmax = end;
    }
    const uint64_t bmin = snap->bda_min;
    const uint64_t bmax = snap->bda_max;
    std::shared_ptr<const RtActivePoolSnapshot> old_snap;
    {
        os::CheckedExclusiveLock slk(active_snapshot_mu_);
        old_snap = std::move(active_snapshot_);
        active_snapshot_ = empty ? nullptr : std::move(snap);
        const uint64_t seq = snapshot_seq_.load(std::memory_order_relaxed);
        snapshot_seq_.store(seq + 1u, std::memory_order_relaxed);
        std::atomic_thread_fence(std::memory_order_release);
        pool_ranges_count_.store(range_count, std::memory_order_relaxed);
        pool_va_min_.store(pmin, std::memory_order_relaxed);
        pool_va_max_.store(pmax, std::memory_order_relaxed);
        bda_min_.store(bmin, std::memory_order_relaxed);
        bda_max_.store(bmax, std::memory_order_relaxed);
        if (active_snapshot_) {
            const uint32_t inline_n = std::min(range_count, kInlinePoolRangeCap);
            for (uint32_t i = 0; i < inline_n; ++i) {
                pool_ranges_inline_[i].base.store(active_snapshot_->pool_ranges[i].first, std::memory_order_relaxed);
                pool_ranges_inline_[i].end.store(active_snapshot_->pool_ranges[i].second, std::memory_order_relaxed);
            }
        }
        has_active_buffers_.store(has_bufs, std::memory_order_relaxed);
        has_active_snapshot_.store(!empty, std::memory_order_relaxed);
        std::atomic_thread_fence(std::memory_order_release);
        snapshot_seq_.store(seq + 2u, std::memory_order_release);
    }
    // Destroy `old_snap` outside `active_snapshot_mu_`.
}

void RtRegistry::reset() {
    std::vector<RtActivePoolState> to_free;
    VkDeviceContext* prev_ctx = nullptr;
    {
        os::CheckedLockGuard lock(mu_);
        to_free.swap(active_pools_);
        prev_ctx = commit_ctx_;
        next_id_ = 1;
        targets_.clear();
        access_slots_.clear();
        image_to_obj_.clear();
        resource_to_obj_.clear();
        committed_base_va_to_img_.clear();
        pending_placed_alias_.clear();
        pool_ranges_.clear();
        commit_ctx_ = nullptr;
        hooks_bound_.store(0, std::memory_order_release);
        hooks_failed_.store(0, std::memory_order_release);
        failed_hook_names_.clear();
        pass_id_changes_.store(0, std::memory_order_release);
        last_pass_id_.store(UINT32_MAX, std::memory_order_release);
        slot70_registry_hits_.store(0, std::memory_order_release);
        checking_.reset();
        rt_pool_checking_clear_pipelines();
        register_texture_calls_ = 0;
        register_buffer_calls_ = 0;
        set_alias_list_calls_ = 0;
        commit_count_ = 0;
        decommit_count_ = 0;
        rt_pool_images_created_ = 0;
        placed_alias_images_created_ = 0;
        dump_path_.clear();
        dump_ctx_ = {};
        planned_resolver_ = {};
        g_tls_create_scope = {};
        g_tls_commit_scope = {};
        g_tls_placed_alias_scope = {};
        publish_snapshots_locked();
    }
    if (prev_ctx)
        prev_ctx->gpu_memory().set_committed_pool_ranges({});
    teardown_active_pools(to_free);
}

void RtRegistry::sync_slot_lifetime_locked(RtTargetRecord& rec) noexcept {
    if (!rec.slot)
        return;
    rec.slot->guest_obj.store(rec.guest_obj, std::memory_order_relaxed);
    const uint64_t packed =
        (rec.has_lifetime && rec.committed) ? rt_pack_lifetime(rec.first_phase, rec.last_phase) : kRtInactiveLifetime;
    rec.slot->lifetime_packed.store(packed, std::memory_order_release);
}

void RtRegistry::set_dump_path(std::string path) {
    os::CheckedLockGuard lock(mu_);
    dump_path_ = std::move(path);
}

void RtRegistry::set_dump_context(const RtDumpContext& ctx) {
    os::CheckedLockGuard lock(mu_);
    dump_ctx_ = ctx;
}

bool RtRegistry::try_set_dump_context(const RtDumpContext& ctx) {
    if (!mu_.try_lock())
        return false;
    os::CheckedUniqueLock lock(mu_, std::adopt_lock);
    dump_ctx_ = ctx;
    return true;
}

void RtRegistry::set_planned_reqs_resolver(const RtPlannedReqsResolver& resolver) {
    os::CheckedLockGuard lock(mu_);
    planned_resolver_ = resolver;
}

void RtRegistry::note_hook_bound() noexcept {
    hooks_bound_.fetch_add(1, std::memory_order_acq_rel);
}

void RtRegistry::note_hook_bind_failed(const char* rule_name) {
    const uint32_t failed = hooks_failed_.fetch_add(1, std::memory_order_acq_rel) + 1u;
    const uint32_t bound = hooks_bound_.load(std::memory_order_acquire);
    {
        os::CheckedLockGuard lock(mu_);
        if (rule_name && *rule_name)
            failed_hook_names_.emplace_back(rule_name);
    }
    char quoted[256];
    DIAG(gpu_rt_registry_info, "kind=partial_bind bound=%u expected=8 failed=%u rule=%s", bound, failed,
         diag::quote(quoted, sizeof quoted, (rule_name && *rule_name) ? rule_name : "?"));
}

void RtRegistry::set_hooks_bound_for_test(uint32_t count) noexcept {
    hooks_bound_.store(count, std::memory_order_release);
}

void RtRegistry::on_register_object(const RtGuestObjectInfo& info) {
    if (!info.guest_obj)
        return;
    os::CheckedLockGuard lock(mu_);
    if (info.res_kind == RtResourceKind::Texture)
        ++register_texture_calls_;
    else
        ++register_buffer_calls_;

    auto [it, inserted] = targets_.try_emplace(info.guest_obj);
    RtTargetRecord& rec = it->second;
    if (inserted) {
        rec.id = next_id_++;
        rec.guest_obj = info.guest_obj;
        rec.slot = &access_slots_.emplace_back();
    } else {
        if (rec.host_image)
            image_to_obj_.erase(rec.host_image);
        if (rec.d3d_resource)
            resource_to_obj_.erase(rec.d3d_resource);
        if (rec.guest_va) {
            auto vit = committed_base_va_to_img_.find(rec.guest_va);
            if (vit != committed_base_va_to_img_.end() && vit->second == rec.host_image)
                committed_base_va_to_img_.erase(vit);
        }
        rec.host_image = nullptr;
        rec.d3d_resource = nullptr;
        rec.image_id = 0;
        rec.committed = false;
        rec.alias_list_set = false;
        rec.declared_aliases.clear();
        rec.has_d3d_desc = false;
        rec.planned = {};
        rec.planned_reqs_valid = false;
        rec.planned_offset = 0;
        rec.planned_group_index = UINT32_MAX;
        rec.planned_dedicated = false;
        rec.planned_shares_memory = false;
        if (!rec.slot)
            rec.slot = &access_slots_.emplace_back();
    }
    rec.pool_kind = info.pool_kind;
    rec.res_kind = info.res_kind;
    rec.pool_index = info.pool_index;
    rec.node_index = info.node_index;
    rec.first_phase = info.first_phase;
    rec.last_phase = info.last_phase;
    rec.has_lifetime = info.has_lifetime;
    if (!info.name.empty())
        rec.name = info.name;
    if (info.metadata_key)
        rec.metadata_key = info.metadata_key;
    rec.width = info.width;
    rec.height = info.height;
    rec.depth_or_array = info.depth_or_array;
    rec.mips = info.mips;
    rec.samples = info.samples ? info.samples : 1u;
    rec.dimension = info.dimension;
    rec.dxgi_format = info.dxgi_format;
    rec.bind_flags = info.bind_flags;
    rec.resource_flags = info.resource_flags;
    rec.usage_flags = info.usage_flags;
    rec.element_count = info.element_count;
    rec.element_stride = info.element_stride;
    sync_slot_lifetime_locked(rec);
}

void RtRegistry::on_create_begin(uint64_t guest_obj, uint64_t expected_va) noexcept {
    g_tls_create_scope.guest_obj = guest_obj;
    g_tls_create_scope.expected_va = expected_va;
    ++g_tls_create_scope.depth;
}

void RtRegistry::on_create_end(uint64_t guest_obj, void* d3d_resource) noexcept {
    if (g_tls_create_scope.depth > 0)
        --g_tls_create_scope.depth;
    if (g_tls_create_scope.depth == 0) {
        g_tls_create_scope.guest_obj = 0;
        g_tls_create_scope.expected_va = 0;
    }
    if (!guest_obj || !d3d_resource)
        return;
    os::CheckedLockGuard lock(mu_);
    auto it = targets_.find(guest_obj);
    if (it != targets_.end() && !it->second.d3d_resource) {
        it->second.d3d_resource = d3d_resource;
        resource_to_obj_[d3d_resource] = guest_obj;
    }
}

void RtRegistry::on_placed_alias_create_begin(uint64_t va, uint64_t backing_bytes) noexcept {
    g_tls_placed_alias_scope.va = va;
    g_tls_placed_alias_scope.backing_bytes = backing_bytes;
    ++g_tls_placed_alias_scope.depth;
}

void RtRegistry::on_placed_alias_create_end() noexcept {
    if (g_tls_placed_alias_scope.depth > 0)
        --g_tls_placed_alias_scope.depth;
    if (g_tls_placed_alias_scope.depth == 0) {
        g_tls_placed_alias_scope.va = 0;
        g_tls_placed_alias_scope.backing_bytes = 0;
    }
}

uint64_t RtRegistry::active_commit_guest_obj() const noexcept {
    if (g_tls_commit_scope.depth == 0 || g_tls_create_scope.depth == 0)
        return 0;
    return g_tls_create_scope.guest_obj;
}

bool RtRegistry::active_placed_alias_scope(uint64_t& out_va, uint64_t& out_backing_bytes) const noexcept {
    if (g_tls_placed_alias_scope.depth == 0 || !g_tls_placed_alias_scope.va || !g_tls_placed_alias_scope.backing_bytes)
        return false;
    out_va = g_tls_placed_alias_scope.va;
    out_backing_bytes = g_tls_placed_alias_scope.backing_bytes;
    return true;
}

RtAccessSlot* RtRegistry::on_commit_texture_created(uint64_t guest_obj, VkDeviceContext* ctx, void* d3d_resource,
                                                    Image* img, uint64_t image_id, uint64_t va, uint64_t guest_bytes,
                                                    const D3D12ResourceDesc& desc, uint64_t caller) {
    PendingMismatch ev{};
    RtAccessSlot* bound_slot = nullptr;
    {
        os::CheckedLockGuard lock(mu_);
        ++rt_pool_images_created_;
        if (checking_.enabled.load(std::memory_order_relaxed))
            checking_.mismatches.note_check(RtMismatchKind::UntrackedRtPoolImage);
        if (ctx)
            commit_ctx_ = ctx;
        auto it = guest_obj ? targets_.find(guest_obj) : targets_.end();
        if (it == targets_.end()) {
            if (checking_.enabled.load(std::memory_order_relaxed) && hooks_bound_.load(std::memory_order_acquire) > 0 &&
                hooks_failed_.load(std::memory_order_acquire) == 0) {
                char buf[256];
                std::snprintf(buf, sizeof buf,
                              "img=#%" PRIu64 " va=0x%" PRIx64 " bytes=%" PRIu64 " %llux%ux%u dxgi=%u caller=0x%" PRIx64
                              " scope_obj=0x%" PRIx64,
                              image_id, va, guest_bytes, static_cast<unsigned long long>(desc.width), desc.height,
                              desc.depth_or_array_size, desc.format, caller, guest_obj);
                ev = checking_.mismatches.record_text(RtMismatchKind::UntrackedRtPoolImage, buf);
            }
        } else {
            RtTargetRecord& rec = it->second;
            if (rec.host_image && rec.host_image != img)
                image_to_obj_.erase(rec.host_image);
            if (rec.d3d_resource && rec.d3d_resource != d3d_resource)
                resource_to_obj_.erase(rec.d3d_resource);
            rec.d3d_resource = d3d_resource;
            rec.host_image = img;
            rec.image_id = image_id;
            rec.guest_va = va;
            rec.guest_bytes = guest_bytes;
            rec.d3d_flags = desc.flags;
            rec.d3d_desc = desc;
            rec.has_d3d_desc = true;
            rec.planned = {};
            rec.planned_reqs_valid = false;
            rec.width = static_cast<uint32_t>(desc.width);
            rec.height = desc.height;
            rec.depth_or_array = desc.depth_or_array_size;
            rec.mips = desc.mip_levels;
            rec.samples = desc.sample_desc.count ? desc.sample_desc.count : 1u;
            rec.dxgi_format = desc.format;
            if (img)
                image_to_obj_[img] = rec.guest_obj;
            if (d3d_resource)
                resource_to_obj_[d3d_resource] = rec.guest_obj;
            if (!rec.slot)
                rec.slot = &access_slots_.emplace_back();
            sync_slot_lifetime_locked(rec);
            bound_slot = rec.slot;
        }
    }
    emit_mismatch_event(ev);
    return bound_slot;
}

RtAccessSlot* RtRegistry::on_commit_buffer_created(uint64_t guest_obj, VkDeviceContext* ctx, void* d3d_resource,
                                                   uint64_t va, uint64_t bytes, const D3D12ResourceDesc& desc,
                                                   uint64_t /*caller*/) {
    if (!guest_obj)
        return nullptr;
    os::CheckedLockGuard lock(mu_);
    if (ctx)
        commit_ctx_ = ctx;
    auto it = targets_.find(guest_obj);
    if (it == targets_.end())
        return nullptr;
    RtTargetRecord& rec = it->second;
    if (rec.d3d_resource && rec.d3d_resource != d3d_resource)
        resource_to_obj_.erase(rec.d3d_resource);
    rec.d3d_resource = d3d_resource;
    rec.guest_va = va;
    rec.guest_bytes = bytes;
    rec.d3d_flags = desc.flags;
    rec.d3d_desc = desc;
    rec.has_d3d_desc = true;
    rec.planned = {};
    rec.planned_reqs_valid = false;
    if (d3d_resource)
        resource_to_obj_[d3d_resource] = rec.guest_obj;
    if (!rec.slot)
        rec.slot = &access_slots_.emplace_back();
    sync_slot_lifetime_locked(rec);
    return rec.slot;
}

void RtRegistry::on_placed_alias_texture_created(void* d3d_resource, Image* img, uint64_t image_id, uint64_t va,
                                                 uint64_t guest_bytes, const D3D12ResourceDesc& desc) {
    if (!d3d_resource || !img)
        return;
    os::CheckedLockGuard lock(mu_);
    ++placed_alias_images_created_;
    if (checking_.enabled.load(std::memory_order_relaxed))
        checking_.mismatches.note_check(RtMismatchKind::UntrackedPlacedAliasImage);
    pending_placed_alias_[d3d_resource] = {d3d_resource, img, image_id, va, guest_bytes, desc};
}

void RtRegistry::on_set_alias_list(uint64_t guest_obj, const uint64_t* aliases, uint32_t count,
                                   const RtGuestObjectInfo* fallback_info) {
    if (!guest_obj)
        return;
    os::CheckedLockGuard lock(mu_);
    ++set_alias_list_calls_;

    auto [it, inserted] = targets_.try_emplace(guest_obj);
    RtTargetRecord& rec = it->second;
    if (inserted) {
        rec.id = next_id_++;
        rec.guest_obj = guest_obj;
        rec.pool_kind = RtPoolKind::PlacedAlias;
        rec.has_lifetime = false;
    }

    // When a placed-alias render target is rebuilt at a reused guest_obj address (even if the previous record was
    // an older PlacedAlias or a freed RtPool object, and even if the COM resource pointer itself was reused),
    // adopt the new pending VkImage/COM resource and clean up any stale reverse-map entries.
    void* const candidate_res = fallback_info ? fallback_info->d3d_resource : (inserted ? nullptr : rec.d3d_resource);
    auto pit = candidate_res ? pending_placed_alias_.find(candidate_res) : pending_placed_alias_.end();
    const bool has_pending = (pit != pending_placed_alias_.end());
    const bool placed_res_changed = !inserted && rec.pool_kind == RtPoolKind::PlacedAlias && fallback_info &&
                                    fallback_info->d3d_resource && fallback_info->d3d_resource != rec.d3d_resource;

    if (inserted || has_pending || placed_res_changed) {
        if (!inserted) {
            if (rec.host_image) {
                image_to_obj_.erase(rec.host_image);
                if (rec.guest_va) {
                    auto vit = committed_base_va_to_img_.find(rec.guest_va);
                    if (vit != committed_base_va_to_img_.end() && vit->second == rec.host_image)
                        committed_base_va_to_img_.erase(vit);
                }
            }
            if (rec.d3d_resource)
                resource_to_obj_.erase(rec.d3d_resource);
            rec.host_image = nullptr;
            rec.d3d_resource = nullptr;
            rec.image_id = 0;
            rec.committed = false;
            rec.has_d3d_desc = false;
            rec.pool_kind = RtPoolKind::PlacedAlias;
            rec.has_lifetime = false;
            rec.first_phase = 0;
            rec.last_phase = 0;
            rec.planned = {};
            rec.planned_reqs_valid = false;
            rec.planned_offset = 0;
            rec.planned_group_index = UINT32_MAX;
            rec.planned_dedicated = false;
            rec.planned_shares_memory = false;
        }
        if (fallback_info) {
            rec.res_kind = fallback_info->res_kind;
            rec.name = fallback_info->name;
            rec.metadata_key = fallback_info->metadata_key;
            rec.width = fallback_info->width;
            rec.height = fallback_info->height;
            rec.depth_or_array = fallback_info->depth_or_array;
            rec.mips = fallback_info->mips;
            rec.samples = fallback_info->samples ? fallback_info->samples : 1u;
            rec.dimension = fallback_info->dimension;
            rec.dxgi_format = fallback_info->dxgi_format;
            rec.bind_flags = fallback_info->bind_flags;
            rec.resource_flags = fallback_info->resource_flags;
            rec.usage_flags = fallback_info->usage_flags;
            rec.guest_va = fallback_info->guest_va;
            rec.d3d_resource = fallback_info->d3d_resource;
        }
        if (has_pending) {
            const PendingPlacedAlias& p = pit->second;
            rec.d3d_resource = p.d3d_resource;
            rec.host_image = p.host_image;
            rec.image_id = p.image_id;
            rec.guest_va = p.va;
            rec.guest_bytes = p.guest_bytes;
            rec.console_bytes = p.guest_bytes;
            rec.d3d_flags = p.desc.flags;
            rec.d3d_desc = p.desc;
            rec.has_d3d_desc = true;
            rec.width = static_cast<uint32_t>(p.desc.width);
            rec.height = p.desc.height;
            rec.depth_or_array = p.desc.depth_or_array_size;
            rec.mips = p.desc.mip_levels;
            rec.samples = p.desc.sample_desc.count ? p.desc.sample_desc.count : 1u;
            rec.dxgi_format = p.desc.format;
            rec.committed = true;
            if (rec.host_image)
                image_to_obj_[rec.host_image] = guest_obj;
            if (rec.d3d_resource)
                resource_to_obj_[rec.d3d_resource] = guest_obj;
            pending_placed_alias_.erase(pit);
        } else if (rec.d3d_resource) {
            resource_to_obj_[rec.d3d_resource] = guest_obj;
        }
        if (!rec.slot)
            rec.slot = &access_slots_.emplace_back();
        sync_slot_lifetime_locked(rec);
    }

    rec.declared_aliases.clear();
    if (aliases && count) {
        rec.declared_aliases.reserve(count);
        for (uint32_t i = 0; i < count; ++i) {
            if (aliases[i] && aliases[i] != guest_obj)
                rec.declared_aliases.push_back(aliases[i]);
        }
        std::sort(rec.declared_aliases.begin(), rec.declared_aliases.end());
        rec.declared_aliases.erase(std::unique(rec.declared_aliases.begin(), rec.declared_aliases.end()),
                                   rec.declared_aliases.end());
    }
    rec.alias_list_set = true;
}

void RtRegistry::on_commit_begin(uint32_t pool_index, uint64_t /*record_count*/) {
    bool already_committed = false;
    {
        os::CheckedLockGuard lock(mu_);
        for (const RtActivePoolState& ps : active_pools_) {
            if (ps.pool_index == pool_index) {
                already_committed = true;
                break;
            }
        }
        if (!already_committed) {
            for (const PoolRange& pr : pool_ranges_) {
                if (pr.pool_index == pool_index && pr.size != 0) {
                    already_committed = true;
                    break;
                }
            }
        }
    }
    if (already_committed) {
        DIAG(gpu_rt_pool_unplanned_access, "op=recommit_begin pool=%u detail=recommit_without_decommit", pool_index);
        char msg[160];
        std::snprintf(msg, sizeof msg, "RT pool %u re-committed without calling on_decommit_all()", pool_index);
        stop_loudly(msg, 0);
    }
    g_tls_commit_scope.pool_index = pool_index;
    ++g_tls_commit_scope.depth;
}

void RtRegistry::on_commit_end(uint32_t pool_index, uint64_t pool_base, uint64_t pool_size, uint64_t console_peak_bytes,
                               const RtCommitRecord* records, uint64_t record_count) {
    if (g_tls_commit_scope.depth > 0)
        --g_tls_commit_scope.depth;

    VkDeviceContext* ctx = nullptr;
    std::vector<RtPoolBindItem> bind_items;
    std::vector<RtPlanInput> plan_inputs;
    std::vector<std::pair<uint64_t, uint64_t>> committed_ranges;
    std::vector<PendingMismatch> check_events;
    std::string dump_path;
    std::string recommit_error;

    {
        os::CheckedLockGuard lock(mu_);
        ++commit_count_;
        ctx = commit_ctx_;

        bool updated_pool = false;
        for (PoolRange& pr : pool_ranges_) {
            if (pr.pool_index == pool_index) {
                pr.base = pool_base;
                pr.size = pool_size;
                pr.console_peak_bytes = console_peak_bytes;
                updated_pool = true;
                break;
            }
        }
        if (!updated_pool)
            pool_ranges_.push_back({pool_index, pool_base, pool_size, console_peak_bytes});

        for (const PoolRange& pr : pool_ranges_) {
            if (pr.base && pr.size) {
                const uint64_t end = (pr.size <= UINT64_MAX - pr.base) ? (pr.base + pr.size) : UINT64_MAX;
                committed_ranges.emplace_back(pr.base, end);
            }
        }

        if (records && record_count) {
            for (uint64_t i = 0; i < record_count; ++i) {
                const RtCommitRecord& cr = records[i];
                if (!cr.guest_obj)
                    continue;
                auto it = targets_.find(cr.guest_obj);
                if (it == targets_.end())
                    continue;
                RtTargetRecord& rec = it->second;
                rec.pool_index = pool_index;
                rec.console_bytes = cr.console_bytes;
                if (cr.guest_va)
                    rec.guest_va = cr.guest_va;
                rec.committed = true;
                sync_slot_lifetime_locked(rec);
            }
        }

        cross_check_pool_locked(pool_index, check_events);

        // Gather all committed RT-pool targets in `pool_index` that need host-planned Vulkan binding.
        if (ctx) {
            for (const RtActivePoolState& ps : active_pools_) {
                if (ps.pool_index == pool_index) {
                    char msg[256];
                    std::snprintf(msg, sizeof msg,
                                  "RT pool %u re-committed while already active without decommit (refusing to destroy "
                                  "live bound images/buffers in place)",
                                  pool_index);
                    recommit_error = msg;
                    break;
                }
            }

            std::vector<RtTargetRecord*> ordered;
            ordered.reserve(targets_.size());
            for (auto& [_, rec] : targets_) {
                if (rec.pool_kind != RtPoolKind::RtPool || rec.pool_index != pool_index || !rec.committed)
                    continue;
                if (rec.res_kind == RtResourceKind::Texture && rec.host_image && rec.has_d3d_desc) {
                    if (rec.host_image->image != VK_NULL_HANDLE && recommit_error.empty()) {
                        char msg[320];
                        std::snprintf(msg, sizeof msg,
                                      "RT pool %u re-commit found live VkImage on %s without decommit (refusing to "
                                      "destroy live VkImage in place)",
                                      pool_index, rt_format_target_label(rec).c_str());
                        recommit_error = msg;
                    }
                    ordered.push_back(&rec);
                } else if (rec.res_kind == RtResourceKind::Buffer && rec.guest_bytes > 0 && rec.guest_va != 0) {
                    ordered.push_back(&rec);
                }
            }
            std::sort(ordered.begin(), ordered.end(),
                      [](const RtTargetRecord* a, const RtTargetRecord* b) { return a->id < b->id; });
            bind_items.reserve(ordered.size());
            plan_inputs.reserve(ordered.size());
            for (RtTargetRecord* rec : ordered) {
                RtPoolBindItem bi{};
                bi.guest_obj = rec->guest_obj;
                bi.is_buffer = (rec->res_kind == RtResourceKind::Buffer);
                bi.has_lifetime = rec->has_lifetime;
                bi.first_phase = rec->first_phase;
                bi.last_phase = rec->last_phase;
                bi.guest_va = rec->guest_va;
                bi.guest_bytes = rec->guest_bytes;
                bi.d3d_desc = rec->d3d_desc;
                bi.image = rec->host_image;
                bi.d3d_resource = rec->d3d_resource;
                bind_items.push_back(bi);

                RtPlanInput pi{};
                pi.id = rec->id;
                pi.is_buffer = bi.is_buffer;
                pi.has_lifetime = rec->has_lifetime;
                pi.first_phase = rec->first_phase;
                pi.last_phase = rec->last_phase;
                plan_inputs.push_back(std::move(pi));
            }
        }

        dump_path = dump_path_;
    }

    for (const PendingMismatch& ev : check_events)
        emit_mismatch_event(ev);

    if (!recommit_error.empty())
        stop_loudly(recommit_error.c_str(), 0);

    if (ctx && !bind_items.empty()) {
        // Query real Vulkan memory requirements outside mu_.
        std::vector<RtPlannedMemoryReqs> reqs_vec(bind_items.size());
        for (size_t i = 0; i < bind_items.size(); ++i) {
            if (bind_items[i].is_buffer)
                ctx->query_planned_buffer_memory_requirements(bind_items[i].guest_bytes, reqs_vec[i]);
            else
                ctx->query_planned_image_memory_requirements(bind_items[i].d3d_desc, reqs_vec[i]);
            plan_inputs[i].size = reqs_vec[i].alias_size;
            plan_inputs[i].alignment = std::max<uint64_t>(reqs_vec[i].alias_alignment, 1u);
            plan_inputs[i].memory_type_bits = reqs_vec[i].memory_type_bits;
            plan_inputs[i].requires_dedicated = reqs_vec[i].requires_dedicated;
        }

        // the title's secondary UI/pause/loading schedule (verified via CRenderPhaseMgr_SetScenePhasesEnabled
        // 0x1427e5980, CRenderer_CreateRenderPhases 0x141d87ef0, CHud_ExecuteDrawList 0x140fdaae0,
        // PostFX_Draw 0x1417bd7f0, and CRenderer_DrawSessionLoading 0x144fd1b20):
        // When scene phases (+0x760 == 1) are suspended, non-scene phases keep executing repeatedly:
        //   [0x13..0x14] CRenderPhaseDlHash085DBB73_Draw (0x140986af0)
        //   [0x20..0x21] CRenderPhaseComputeTasks_Draw (0x140c02540)
        //   [0x22..0x23] CRenderPhaseDlHash3FD11B34_Draw (0x1409ad250)
        //   [0x87..max]  PostFX_Draw (0x1417bd7f0 via CHud/SessionLoading) + CHud + FinalDisplay
        // Targets carried from scene phases into PostFX (first < 0x87 && last >= 0x87, e.g. gbuf0/1/2/optional)
        // keep their last 3D-frame contents across repeated pause frames and must not alias with any target
        // active in those pause-running ranges (e.g. PostFX stage_targets[0] [0x9c..0xa4]).
        static constexpr RtPlanPhaseRange kPauseActiveRanges[] = {
            {0x13u, 0x14u},
            {0x20u, 0x23u},
            {0x87u, UINT32_MAX},
        };
        static constexpr RtPlanSubSchedule kTitleViSubSchedules[] = {
            {0x87u, kPauseActiveRanges},
        };
        // Async-compute / graphics overlap windows proven from game gfxGpuSync edges and RTX 5080 timelines:
        // keep targets alive during these async compute phases from sharing host-planned memory with concurrent
        // universal-queue targets so q0 handoffs never falsely serialize behind q1/q2 while avoiding the 0x3d
        // buffer-reuse cliff (25 MiB [0x03..0x34] + 50 MiB [0x03..0x36] buffers reused at 0x3d..0x44, which would
        // bloat RT-pool backing by +80..100 MiB and thrash L2):
        // - 0x20..0x21 (GFX_PASS_COMPUTE_TASKS ped skinning/hair) overlaps q0 up to GBuffer 0x28.
        // - 0x29 (GFX_PASS_RT_BVH_BUILD RT BLAS/TLAS) overlaps q0 across 0x2a..0x3c (+1.91 MiB total, 4592 shared
        //   pairs preserved vs 4628 baseline).
        // - 0x31 (CS_DepthProcessingHBO + ptxRender_UpdateGpuParticlesAndPrerender) overlaps q0 across 0x32..0x3c.
        // - 0x52..0x53, 0x58, 0x6f (particles/water/postfx compute) overlap q0 through 0x7c (+0 MiB over 0x73).
        static constexpr RtPlanAsyncOverlapWindow kTitleViAsyncOverlapWindows[] = {
            {0x20u, 0x21u, 0x28u}, // async compute 0x20..0x21 vs q0 GBuffer 0x28
            {0x29u, 0x29u, 0x3cu}, // async RT BLAS/TLAS 0x29 vs q0 0x2a..0x3c (stops before 0x3d buffer-reuse cliff)
            {0x31u, 0x31u, 0x3cu}, // async HBO + GpuParticleUpdate 0x31 vs q0 0x32..0x3c (stops before 0x3d cliff)
            {0x52u, 0x53u, 0x7cu}, // async compute 0x52..0x53 vs q0 0x54..0x7c
            {0x58u, 0x58u, 0x7cu}, // async compute 0x58 vs q0 0x59..0x7c
            {0x6fu, 0x6fu, 0x7cu}, // async compute 0x6f vs q0 0x70..0x7c
        };

        const uint64_t gran = ctx->buffer_image_granularity();
        const uint32_t dev_local_mask = ctx->device_local_memory_type_mask();
        RtPlanResult plan =
            plan_rt_pool(plan_inputs, gran, dev_local_mask, kTitleViSubSchedules, kTitleViAsyncOverlapWindows);
        const char* bad = nullptr;
        if (!verify_rt_pool_plan(plan_inputs, plan, gran, &bad, kTitleViSubSchedules, kTitleViAsyncOverlapWindows)) {
            char msg[256];
            std::snprintf(msg, sizeof msg, "RT pool %u plan verification failed: %s", pool_index, bad ? bad : "?");
            stop_loudly(msg, 0);
        }

        RtActivePoolState active{};
        active.pool_index = pool_index;
        active.ctx = ctx;
        ctx->bind_rt_pool_plan(plan, bind_items, active);
        active.plan = std::move(plan);

        {
            os::CheckedLockGuard lock(mu_);
            for (size_t i = 0; i < bind_items.size(); ++i) {
                auto it = targets_.find(bind_items[i].guest_obj);
                if (it == targets_.end())
                    continue;
                RtTargetRecord& rec = it->second;
                rec.planned = reqs_vec[i];
                rec.planned_reqs_valid = true;
                const RtPlanPlacement& pl = active.plan.placements[i];
                rec.planned_offset = pl.offset;
                rec.planned_group_index = pl.group_index;
                rec.planned_dedicated = pl.dedicated;
                rec.planned_shares_memory = pl.shares_memory;
                if (!bind_items[i].is_buffer && rec.host_image && rec.guest_va)
                    committed_base_va_to_img_[rec.guest_va] = rec.host_image;
                if (bind_items[i].is_buffer && bind_items[i].out_buffer) {
                    bind_items[i].out_buffer->first_phase = rec.first_phase;
                    bind_items[i].out_buffer->last_phase = rec.last_phase;
                    bind_items[i].out_buffer->has_lifetime = rec.has_lifetime;
                }
            }
            active_pools_.push_back(std::move(active));
            publish_snapshots_locked();
        }
        ctx->gpu_memory().set_committed_pool_ranges(committed_ranges);
    } else {
        // Synthetic / headless unit tests without a VkDeviceContext: still publish committed_base_va_to_img_.
        os::CheckedLockGuard lock(mu_);
        for (const auto& [_, rec] : targets_) {
            if (rec.pool_kind == RtPoolKind::RtPool && rec.pool_index == pool_index && rec.committed &&
                rec.res_kind == RtResourceKind::Texture && rec.host_image && rec.guest_va) {
                committed_base_va_to_img_[rec.guest_va] = rec.host_image;
            }
        }
        publish_snapshots_locked();
    }

    if (!dump_path.empty())
        write_dump(dump_path);
}

void RtRegistry::on_decommit_all() {
    // grcDevice_ProcessRtPoolSuspend (0x142473560) calls grcGpuSubmit_RetireAllFrames (0x140126880), which drains
    // only the direct graphics present ring and does not flush/wait every non-graphics lane (unlike
    // grcGpuSubmit_FlushAndWaitAll 0x145eb2a00). Refuse to tear down active pool backing while GPU work is in flight.
    std::vector<RtActivePoolState> to_free;
    VkDeviceContext* ctx = nullptr;
    bool inflight_stop = false;
    uint32_t active_pool_cnt = 0;
    {
        os::CheckedLockGuard lock(mu_);
        ctx = commit_ctx_;
        if (ctx && !active_pools_.empty() && ctx->has_inflight_gpu_work()) {
            inflight_stop = true;
            active_pool_cnt = static_cast<uint32_t>(active_pools_.size());
        } else {
            ++decommit_count_;
            to_free.swap(active_pools_);
            pool_ranges_.clear();
            committed_base_va_to_img_.clear();
            for (auto& [_, rec] : targets_) {
                if (rec.pool_kind != RtPoolKind::RtPool)
                    continue;
                if (rec.host_image)
                    image_to_obj_.erase(rec.host_image);
                if (rec.d3d_resource)
                    resource_to_obj_.erase(rec.d3d_resource);
                rec.committed = false;
                rec.alias_list_set = false;
                rec.declared_aliases.clear();
                rec.host_image = nullptr;
                rec.d3d_resource = nullptr;
                rec.image_id = 0;
                rec.guest_va = 0;
                rec.planned_offset = 0;
                rec.planned_group_index = UINT32_MAX;
                rec.planned_dedicated = false;
                rec.planned_shares_memory = false;
                sync_slot_lifetime_locked(rec);
            }
            publish_snapshots_locked();
        }
    }
    if (inflight_stop) {
        DIAG(gpu_rt_pool_decommit_inflight, "active_pools=%u", active_pool_cnt);
        stop_loudly("RT pool decommit entered while GPU work is still in flight", 0);
    }
    if (ctx)
        ctx->gpu_memory().set_committed_pool_ranges({});
    rt_pool_checking_clear_pipelines();
    teardown_active_pools(to_free);
}

void RtRegistry::on_device_shutdown(VkDeviceContext* ctx) {
    if (!ctx)
        return;
    std::vector<RtActivePoolState> to_free;
    {
        os::CheckedLockGuard lock(mu_);
        for (auto it = active_pools_.begin(); it != active_pools_.end();) {
            if (it->ctx == ctx) {
                to_free.push_back(std::move(*it));
                it = active_pools_.erase(it);
            } else {
                ++it;
            }
        }
        if (commit_ctx_ == ctx)
            commit_ctx_ = nullptr;
        publish_snapshots_locked();
    }
    ctx->gpu_memory().set_committed_pool_ranges({});
    rt_pool_checking_clear_pipelines();
    teardown_active_pools(to_free);
}

void RtRegistry::on_set_render_pass_id(uint32_t pass_id) noexcept {
    last_pass_id_.store(pass_id, std::memory_order_relaxed);
    pass_id_changes_.fetch_add(1, std::memory_order_relaxed);
}

void RtRegistry::on_resource_released(const void* d3d_resource, const Image* img) {
    if (!d3d_resource && !img)
        return;
    os::CheckedLockGuard lock(mu_);
    if (d3d_resource) {
        pending_placed_alias_.erase(d3d_resource);
        auto rit = resource_to_obj_.find(d3d_resource);
        if (rit != resource_to_obj_.end()) {
            auto tit = targets_.find(rit->second);
            if (tit != targets_.end() && tit->second.d3d_resource == d3d_resource)
                tit->second.d3d_resource = nullptr;
            resource_to_obj_.erase(rit);
        }
    }
    if (img) {
        auto iit = image_to_obj_.find(img);
        if (iit != image_to_obj_.end()) {
            auto tit = targets_.find(iit->second);
            if (tit != targets_.end() && tit->second.host_image == img) {
                if (tit->second.guest_va) {
                    auto vit = committed_base_va_to_img_.find(tit->second.guest_va);
                    if (vit != committed_base_va_to_img_.end() && vit->second == img)
                        committed_base_va_to_img_.erase(vit);
                }
                tit->second.host_image = nullptr;
            }
            image_to_obj_.erase(iit);
        }
    }
}

Image* RtRegistry::find_committed_image_at_base_va(uint64_t va) {
    if (!is_pool_va(va))
        return nullptr;
    os::CheckedLockGuard lock(mu_);
    auto it = committed_base_va_to_img_.find(va);
    if (it == committed_base_va_to_img_.end() || !it->second)
        return nullptr;
    if (!it->second->try_retain())
        return nullptr;
    slot70_registry_hits_.fetch_add(1, std::memory_order_relaxed);
    return it->second;
}

bool RtRegistry::is_pool_va_slow(uint64_t va) const noexcept {
    os::CheckedSharedLock lk(active_snapshot_mu_);
    if (!active_snapshot_ || active_snapshot_->pool_ranges.empty())
        return false;
    for (const auto& [base, end] : active_snapshot_->pool_ranges)
        if (va >= base && va < end)
            return true;
    return false;
}

bool RtRegistry::lookup_pooled_buffer_by_va(uint64_t va, std::shared_ptr<RtPoolBacking>& out_backing,
                                            uint64_t& out_offset, uint64_t& out_size) const {
    if (!va || !has_active_buffers_.load(std::memory_order_acquire) || !is_pool_va(va))
        return false;
    os::CheckedSharedLock lk(active_snapshot_mu_);
    const RtActivePoolSnapshot* snap = active_snapshot_.get();
    if (!snap || snap->buffers.empty())
        return false;
    auto it = std::upper_bound(snap->buffers.begin(), snap->buffers.end(), va,
                               [](uint64_t key, const RtPooledBuffer* pb) { return key < pb->guest_va; });
    if (it == snap->buffers.begin())
        return false;
    --it;
    const RtPooledBuffer* pb = *it;
    const uint64_t end = (pb->bytes <= UINT64_MAX - pb->guest_va) ? (pb->guest_va + pb->bytes) : UINT64_MAX;
    if (va >= pb->guest_va && va < end && pb->backing) {
        out_backing = pb->backing;
        out_offset = pb->memory_offset;
        out_size = pb->bytes;
        return true;
    }
    return false;
}

bool RtRegistry::lookup_pooled_buffer_by_bda(uint64_t bda, uint64_t desc_bytes, uint16_t pass_id,
                                             std::shared_ptr<RtPoolBacking>& out_backing, uint64_t& out_offset,
                                             uint64_t& out_size, uint64_t& out_guest_va) const {
    if (!bda || !has_active_buffers_.load(std::memory_order_acquire))
        return false;
    for (;;) {
        const uint64_t s0 = snapshot_seq_.load(std::memory_order_acquire);
        if (__builtin_expect((s0 & 1u) != 0u, 0))
            continue;
        const uint64_t blo = bda_min_.load(std::memory_order_relaxed);
        const uint64_t bhi = bda_max_.load(std::memory_order_relaxed);
        std::atomic_thread_fence(std::memory_order_acquire);
        if (__builtin_expect(snapshot_seq_.load(std::memory_order_relaxed) != s0, 0))
            continue;
        if (bda < blo || bda >= bhi)
            return false;
        break;
    }
    os::CheckedSharedLock lk(active_snapshot_mu_);
    const RtActivePoolSnapshot* snap = active_snapshot_.get();
    if (!snap || snap->buffers_by_bda.empty() || bda < snap->bda_min || bda >= snap->bda_max)
        return false;
    // Multiple lifetime-disjoint RtPooledBuffers bound into the same RtPoolBacking at the same or overlapping
    // memory_offset share identical/overlapping Vulkan BDAs. Disambiguate using the V# descriptor's own byte span
    // and the current pass ID, and always report the V# descriptor's exact [backing_offset, backing_offset+desc_bytes)
    // span so a smaller live buffer sharing a BDA with a larger inactive buffer never falsely invalidates adjacent
    // live images.
    const RtPooledBuffer* best = nullptr;
    int best_rank = -1;
    uint64_t best_size = UINT64_MAX;
    for (const RtPooledBuffer* pb : snap->buffers_by_bda) {
        if (pb->device_address > bda)
            break;
        if (!pb->backing || !pb->bytes)
            continue;
        const uint64_t off_in_buf = bda - pb->device_address;
        if (off_in_buf >= pb->bytes)
            continue;
        const uint64_t avail = pb->bytes - off_in_buf;
        const bool fits = (desc_bytes == 0 || desc_bytes <= avail);
        const bool exact = (off_in_buf == 0 && desc_bytes == pb->bytes);
        const bool in_life =
            (pass_id != UINT16_MAX && pb->has_lifetime && pass_id >= pb->first_phase && pass_id <= pb->last_phase);
        int rank = 0;
        if (in_life && exact)
            rank = 5;
        else if (in_life && fits)
            rank = 4;
        else if (in_life)
            rank = 3;
        else if (exact)
            rank = 2;
        else if (fits)
            rank = 1;
        if (!best || rank > best_rank || (rank == best_rank && pb->bytes < best_size)) {
            best = pb;
            best_rank = rank;
            best_size = pb->bytes;
        }
    }
    if (!best)
        return false;
    const uint64_t off_in_buf = bda - best->device_address;
    const uint64_t avail = best->bytes - off_in_buf;
    out_backing = best->backing;
    out_offset = best->memory_offset + off_in_buf;
    out_size = (desc_bytes && desc_bytes <= avail) ? desc_bytes : avail;
    out_guest_va = best->guest_va;
    return true;
}

RtRegistryStats RtRegistry::stats_locked() const {
    RtRegistryStats s{};
    s.hooks_bound = hooks_bound_.load(std::memory_order_acquire);
    s.hooks_failed = hooks_failed_.load(std::memory_order_acquire);
    s.partially_bound = (s.hooks_failed > 0);
    s.failed_hook_names = failed_hook_names_;
    s.register_texture_calls = register_texture_calls_;
    s.register_buffer_calls = register_buffer_calls_;
    s.set_alias_list_calls = set_alias_list_calls_;
    s.commit_count = commit_count_;
    s.decommit_count = decommit_count_;
    s.pass_id_changes = pass_id_changes_.load(std::memory_order_relaxed);
    s.last_pass_id = last_pass_id_.load(std::memory_order_relaxed);
    s.total_targets = targets_.size();
    for (const auto& [_, rec] : targets_) {
        if (rec.pool_kind == RtPoolKind::RtPool) {
            if (rec.res_kind == RtResourceKind::Texture)
                ++s.rt_pool_textures;
            else
                ++s.rt_pool_buffers;
        } else {
            ++s.placed_alias_textures;
        }
        if (rec.committed)
            ++s.committed_targets;
    }
    for (const PoolRange& pr : pool_ranges_) {
        s.console_peak_bytes += pr.console_peak_bytes;
        s.console_va_total_bytes += pr.size;
    }
    for (const RtActivePoolState& ps : active_pools_) {
        s.planned_total_bytes += ps.plan.total_planned_bytes;
        s.planned_aliased_heap_bytes += ps.plan.aliased_heap_bytes;
        s.planned_dedicated_bytes += ps.plan.dedicated_bytes;
        s.planned_logical_sum_bytes += ps.plan.logical_sum_bytes;
        s.planned_chromatic_lb_bytes += ps.plan.chromatic_lower_bound_bytes;
        s.planned_group_count += static_cast<uint32_t>(ps.plan.groups.size());
        s.planned_dedicated_count += ps.plan.dedicated_count;
        s.planned_aliased_images += ps.plan.aliased_image_count;
        s.planned_unaliased_images += ps.plan.non_aliased_image_count;
        s.planned_buffers += static_cast<uint32_t>(ps.buffers.size());
        s.planned_total_shared_pairs += ps.plan.total_shared_pairs;
    }
    s.slot70_registry_hits = slot70_registry_hits_.load(std::memory_order_relaxed);
    s.rt_pool_images_created = rt_pool_images_created_;
    s.placed_alias_images_created = placed_alias_images_created_;
    s.lifetime_checks = checking_.lifetime_checks.load(std::memory_order_relaxed);
    s.target_accesses = checking_.target_accesses.load(std::memory_order_relaxed);
    s.accesses_without_pass_id = checking_.accesses_without_pass_id.load(std::memory_order_relaxed);
    s.accesses_no_pass_ctx_unset = checking_.accesses_no_pass_ctx_unset.load(std::memory_order_relaxed);
    s.accesses_no_pass_no_owner_ctx = checking_.accesses_no_pass_no_owner_ctx.load(std::memory_order_relaxed);
    s.raw_va_pool_refs = checking_.raw_va_pool_refs.load(std::memory_order_relaxed);
    s.raw_va_attributed_buffers = checking_.raw_va_attributed_buffers.load(std::memory_order_relaxed);
    s.raw_va_attributed_textures = checking_.raw_va_attributed_textures.load(std::memory_order_relaxed);
    s.pool_alias_reads = checking_.pool_alias_reads.load(std::memory_order_relaxed);
    s.pool_alias_writes = checking_.pool_alias_writes.load(std::memory_order_relaxed);
    s.pool_alias_discards = checking_.pool_alias_discards.load(std::memory_order_relaxed);
    s.pool_alias_desc_scans = checking_.pool_alias_desc_scans.load(std::memory_order_relaxed);
    s.pool_alias_desc_srv_reads = checking_.pool_alias_desc_srv_reads.load(std::memory_order_relaxed);
    s.pool_alias_desc_uav_writes = checking_.pool_alias_desc_uav_writes.load(std::memory_order_relaxed);
    s.pool_alias_buf_uav_writes = checking_.pool_alias_buf_uav_writes.load(std::memory_order_relaxed);
    s.pool_alias_hazards = checking_.pool_alias_hazards.load(std::memory_order_relaxed);
    s.pool_alias_hazards_declared = checking_.pool_alias_hazards_declared.load(std::memory_order_relaxed);
    s.pool_alias_hazards_undeclared = checking_.pool_alias_hazards_undeclared.load(std::memory_order_relaxed);
    s.pool_alias_hazards_in_lifetime = checking_.pool_alias_hazards_in_lifetime.load(std::memory_order_relaxed);
    s.pool_alias_hazards_out_of_lifetime = checking_.pool_alias_hazards_out_of_lifetime.load(std::memory_order_relaxed);
    s.pool_alias_out_of_lifetime_reads = checking_.pool_alias_out_of_lifetime_reads.load(std::memory_order_relaxed);
    s.pool_alias_reads_no_pass = checking_.pool_alias_reads_no_pass.load(std::memory_order_relaxed);
    {
        std::lock_guard<std::mutex> dl(checking_.detail_mu);
        s.no_pass_ctx_unset_sites.assign(checking_.no_pass_ctx_unset_sites.begin(),
                                         checking_.no_pass_ctx_unset_sites.end());
        std::sort(s.no_pass_ctx_unset_sites.begin(), s.no_pass_ctx_unset_sites.end(),
                  [](const auto& a, const auto& b) { return a.second > b.second; });
        s.first_no_pass_ctx_unset = checking_.first_no_pass_ctx_unset;
        s.first_raw_va_texture = checking_.first_raw_va_texture;
        s.out_of_lifetime_read_sites.assign(checking_.out_of_lifetime_read_sites.begin(),
                                            checking_.out_of_lifetime_read_sites.end());
        std::sort(s.out_of_lifetime_read_sites.begin(), s.out_of_lifetime_read_sites.end(),
                  [](const auto& a, const auto& b) { return a.second > b.second; });
        s.first_out_of_lifetime_read = checking_.first_out_of_lifetime_read;
        s.hazard_sites.assign(checking_.hazard_sites.begin(), checking_.hazard_sites.end());
        std::sort(s.hazard_sites.begin(), s.hazard_sites.end(),
                  [](const auto& a, const auto& b) { return a.second > b.second; });
        s.hazard_sites_overflow = checking_.hazard_sites_overflow;
    }
    s.mismatches = checking_.mismatches;
    s.mismatches.set_checked(RtMismatchKind::LifetimeViolation, s.lifetime_checks);
    s.mismatches.set_checked(RtMismatchKind::UnattributedRawVa, s.raw_va_pool_refs);
    s.dump_path = dump_path_;
    return s;
}

RtRegistryStats RtRegistry::stats() const {
    os::CheckedLockGuard lock(mu_);
    return stats_locked();
}

bool RtRegistry::try_stats(RtRegistryStats& out) const {
    if (!mu_.try_lock())
        return false;
    os::CheckedUniqueLock lock(mu_, std::adopt_lock);
    out = stats_locked();
    return true;
}

std::vector<RtTargetRecord> RtRegistry::snapshot_targets() const {
    os::CheckedLockGuard lock(mu_);
    std::vector<RtTargetRecord> out;
    out.reserve(targets_.size());
    for (const auto& [_, rec] : targets_) {
        RtTargetRecord copy = rec;
        if (rec.slot) {
            copy.access_count = rec.slot->access_count.load(std::memory_order_relaxed);
            copy.observed_min_phase = rec.slot->observed_min_phase.load(std::memory_order_relaxed);
            copy.observed_max_phase = rec.slot->observed_max_phase.load(std::memory_order_relaxed);
        }
        out.push_back(std::move(copy));
    }
    std::sort(out.begin(), out.end(), [](const RtTargetRecord& a, const RtTargetRecord& b) { return a.id < b.id; });
    return out;
}

} // namespace host::gfx
