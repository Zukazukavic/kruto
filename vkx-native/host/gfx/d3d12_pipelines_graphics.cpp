#include "gfx/d3d12_pipelines_internal.h"
#include "gfx/rt_registry.h"

#include <xlat/heap_trace.h>

#include <sstream>

namespace host::gfx {

std::shared_ptr<const GraphicsPacketPipeline> pipeline_graphics_packet(const void* com_pso) {
    const auto* p = static_cast<const XsPipelineState*>(com_pso);
    return p && p->entry ? p->entry->graphics_packet : nullptr;
}

} // namespace host::gfx

namespace host::gfx::pipeline_detail {

// Compiles or restores a monolithic descriptor-heap graphics pipeline (used when `stage_is_overridden(desc)` is true
// so the driver performs full cross-stage dead-output/arithmetic pruning across MS/VS and PS), persisting the driver
// binary and `MonoGfxSidecar` in `PipelineBinaryStore` keyed by both per-stage-digest aliases and full content key.
MonoGraphicsOutcome build_or_restore_mono_graphics(XsDevice* dev, PipelineEntry& entry,
                                                   const GraphicsPipelineDesc& desc, uint64_t desc_hash,
                                                   uint32_t root_key, bool mesh, bool rect,
                                                   VkPrimitiveTopology vi_topology, std::string_view compile_name,
                                                   bool is_deferred, GraphicsBuildTiming& timing) {
    MonoGraphicsOutcome out{};
    auto refuse = [&](const std::string& why) -> MonoGraphicsOutcome {
        entry.refusal = "graphics pipeline (device slot 86) for " + entry.identity + ": " + why;
        return out;
    };
    struct Named {
        const char* name;
        const ShaderProgramRef* ref;
        ProgramStage stage;
        VkShaderStageFlagBits vk;
    };
    const Named order[5] = {mesh ? Named{"MS", &desc.ms, ProgramStage::Mesh, VK_SHADER_STAGE_MESH_BIT_EXT}
                                 : Named{"VS", &desc.vs, ProgramStage::Vertex, VK_SHADER_STAGE_VERTEX_BIT},
                            {"HS", &desc.hs, ProgramStage::Hull, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT},
                            {"DS", &desc.ds, ProgramStage::Domain, VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT},
                            {"GS", &desc.gs, ProgramStage::Geometry, VK_SHADER_STAGE_GEOMETRY_BIT},
                            {"PS", &desc.ps, ProgramStage::Pixel, VK_SHADER_STAGE_FRAGMENT_BIT}};
    for (const Named& n : order) {
        if (n.ref->present() && __builtin_expect(is_program_passed_over(n.ref->hash_fnv1a), 0))
            return refuse(std::string("no translated GPU program for ") + program_identity(n.name, *n.ref) + ": " +
                          kPassOverRefusalMessage);
    }

    PipelineBinaryStore* store = dev->ctx->binary_store();
    const StoreKey skey = store ? store_key_mono_gfx(desc, desc_hash, root_key, dev->ctx->depth_clip_enable_enabled(),
                                                     dev->ctx->eds3_fo_mask())
                                : StoreKey{};
    const bool alias_allowed = store != nullptr && mono_gfx_can_use_alias(desc);
    const PipelineAliases aliases = alias_allowed ? mono_gfx_aliases(desc, skey, dev->ctx->vrs()) : PipelineAliases{};
    const std::string_view cname = compile_name.empty() ? std::string_view(entry.identity) : compile_name;

    auto try_restore_from_sidecar = [&](const MonoGfxSidecar& sc, const std::vector<PipelineBinaryBlob>& blobs,
                                        std::string& fail_why) -> bool {
        if (!reinstall_literal_samplers(dev, sc.samplers)) {
            fail_why = "literal sampler index mismatch";
            return false;
        }
        guard_sw_bvh_fallback_under_elision(dev->ctx, sc.sw_bvh_fallback, entry.stage_hash[0],
                                            sc.stages.empty() ? 0u : sc.stages[0].program_id, "MONO_GFX");
        HeapGraphicsPipeline rp{};
        rp.mesh = mesh;
        rp.desc = &desc;
        rp.topology = vi_topology;
        rp.stage_count = uint32_t(sc.stages.size());
        for (uint32_t i = 0; i < rp.stage_count; ++i) {
            const MonoGfxStageSidecar& st = sc.stages[i];
            rp.stages[i] = {st.stage,    nullptr, &st.specialisation, st.full_subgroups, st.required_subgroup_size,
                            st.native_v1};
        }
        uint32_t vertex_bindings = 0;
        if (!mesh) {
            std::string vwhy;
            vertex_input_for(desc.input_elements, sc.vs_inputs, rp.bindings, rp.attributes, vertex_bindings, vwhy);
            if (!vwhy.empty()) {
                fail_why = vwhy;
                return false;
            }
        }
        const auto t_d0 = std::chrono::steady_clock::now();
        ScopedVkPipeline restored{dev->ctx->device(), dev->ctx->restore_heap_graphics_pipeline(rp, blobs, fail_why)};
        timing.driver += std::chrono::steady_clock::now() - t_d0;
        if (!restored.handle)
            return false;
        for (const auto& st : sc.stages)
            remember_fault_program(st.program_id, st.program_hash);
        entry.root_key = sc.root_key;
        entry.vertex_bindings = vertex_bindings;
        if (!sc.declared_buffer_slots.empty())
            dev->ctx->set_pipeline_native_buffer_slots(&entry, sc.declared_buffer_slots);
        entry.rt_use.store(sc.rt_use, std::memory_order_release);
        entry.pipeline = restored.release();
        ++dev->pipelines_built;
        if (dev->gpl_cache)
            ++dev->gpl_cache->binary_hits;
        if (__builtin_expect(pgo_specialize_enabled() && desc.ps.present() && sc.has_ps_pgo_recipe, 0))
            pgo_register_graphics_non_gpl_pso(dev, &entry, desc, mesh, rect, sc.ps_pgo_recipe);
        return true;
    };

    bool alias_failed = false;
    if (alias_allowed) {
        StoreKey ckey{};
        if (aliases.warm(*store, &ckey)) {
            std::vector<uint8_t> sc_bytes;
            std::vector<PipelineBinaryBlob> blobs;
            MonoGfxSidecar sc;
            std::string fail_why;
            if (!store->lookup(ckey, sc_bytes, blobs)) {
                fail_why = "dangling or corrupt content record for alias";
            } else if (!decode_mono_gfx_sidecar(sc_bytes, sc)) {
                fail_why = "sidecar decode failed";
            } else if (try_restore_from_sidecar(sc, blobs, fail_why)) {
                out.ok = true;
                out.restored = true;
                out.in_cache = true;
                out.persisted = true;
                entry.prebuild_ok = true;
                return out;
            }
            alias_failed = true;
            if (is_deferred && dev->gpl_cache)
                ++dev->gpl_cache->lazy_store_misses;
            record_restore_failure(dev, "MONO GFX", entry.identity, fail_why);
        }
    }

    std::vector<RecordedLiteralSampler> recorded_samplers;
    TranslationContext tc = make_translation_context(dev, store ? &recorded_samplers : nullptr);
    ProgramTranslation t[5];
    HeapGraphicsPipeline p{};
    p.mesh = mesh;
    p.desc = &desc;
    p.topology = vi_topology;
    MonoGfxSidecar sc_out{};
    PipelineRtUse gfx_rt_use = PipelineRtUse::NoRt;
    for (int i = 0; i < 5; ++i) {
        const Named& n = order[i];
        if (!n.ref->present())
            continue;
        configure_stage_translation(tc, n.stage, vertex_translation_payload(mesh, desc.gs.present()), rect);
        tc.dual_src_blend = n.stage == ProgramStage::Pixel && blends_dual_source(desc);
        tc.full_precision_rt_mask = n.stage == ProgramStage::Pixel ? full_precision_rt_mask(desc) : uint8_t(0);
        const auto t_x0 = std::chrono::steady_clock::now();
        const bool found = find_translation(n.ref->hash_fnv1a, n.ref->guest_ptr, n.ref->size_bytes, tc, t[i]);
        timing.xlat += std::chrono::steady_clock::now() - t_x0;
        if (!found)
            return refuse(std::string("no translated GPU program for ") + program_identity(n.name, *n.ref) +
                          (t[i].refusal.empty() ? "" : ": " + t[i].refusal));
        if (t[i].stage != n.stage)
            return refuse(std::string("the translation of the ") + n.name + " is of another stage");
        if (t[i].needs_uniform_control_flow && !dev->ctx->supports_uniform_control_flow())
            return refuse(std::string("the translation of the ") + n.name +
                          " needs VK_KHR_shader_subgroup_uniform_control_flow, which this device lacks");
        if (t[i].needs_image_int64_atomics && !dev->ctx->supports_image_int64_atomics())
            return refuse(std::string("the translation of the ") + n.name +
                          " needs 64-bit image atomics (shaderImageInt64Atomics), which this device lacks");
        if (t[i].launch != LaunchLayout::RootRegisters)
            return refuse(std::string("the translation of the ") + n.name +
                          " reads a root table (only the builder's compute programs do)");
        if (n.stage == ProgramStage::Mesh)
            if (const std::string why = mesh_limits_refusal(t[i], dev->ctx->mesh_limits()); !why.empty())
                return refuse(why);
        guard_sw_bvh_fallback_under_elision(dev->ctx, t[i].sw_bvh_fallback, n.ref->hash_fnv1a, t[i].program_id, n.name);
        sc_out.sw_bvh_fallback |= t[i].sw_bvh_fallback;
        merge_declared_buffer_slots(sc_out.declared_buffer_slots, t[i].declared_buffer_slots);
        gfx_rt_use = combine_pipeline_rt_use(gfx_rt_use, spirv_uses_ray_query(t[i].spirv));
        const bool full_sg = n.stage == ProgramStage::Mesh && t[i].full_subgroups;
        const uint32_t req_sg = n.stage == ProgramStage::Mesh ? t[i].required_subgroup_size : 0;
        p.stages[p.stage_count++] = {n.vk, &t[i].spirv, &t[i].specialisation, full_sg, req_sg, t[i].native_abi};
        sc_out.stages.push_back(
            {n.vk, full_sg, req_sg, t[i].program_id, n.ref->hash_fnv1a, t[i].specialisation, t[i].native_abi});
        if (tc.rect_list_stage) {
            if (desc.gs.present() || desc.hs.present())
                return refuse("a rect list with its own geometry or tessellation stage");
            if (t[i].rect_stage.empty())
                return refuse("topology type 0x13 (rect list), and the vertex program's translation did not hand "
                              "back its rect-list stage");
            p.stages[p.stage_count++] = {
                VK_SHADER_STAGE_GEOMETRY_BIT, &t[i].rect_stage, nullptr, false, 0, t[i].native_abi};
            sc_out.stages.push_back({VK_SHADER_STAGE_GEOMETRY_BIT, false, 0, 0, 0, {}, t[i].native_abi});
            gfx_rt_use = combine_pipeline_rt_use(gfx_rt_use, spirv_uses_ray_query(t[i].rect_stage));
        }
    }
    uint32_t vertex_bindings = 0;
    if (!mesh) {
        std::string vwhy;
        vertex_input_for(desc.input_elements, t[0].inputs, p.bindings, p.attributes, vertex_bindings, vwhy);
        if (!vwhy.empty())
            return refuse(vwhy);
    }
    sc_out.root_key = t[0].root_key;
    sc_out.vs_inputs = t[0].inputs;
    sc_out.rt_use = gfx_rt_use;
    if (desc.ps.present()) {
        sc_out.ps_pgo_recipe = recipe_from_translation(t[4]);
        sc_out.has_ps_pgo_recipe = true;
    }
    if (runtime_config().time_pipelines) {
        for (uint32_t i = 0; i < p.stage_count; ++i) {
            if (const auto* c = p.stages[i].spirv)
                timing.code_hash = timing.code_hash * 31 + fnv1a(c->data(), c->size() * 4);
            if (const auto* sp = p.stages[i].specialisation)
                timing.spec_hash = timing.spec_hash * 31 + fnv1a(sp->data(), sp->size() * sizeof((*sp)[0]));
        }
    }

    StoreKey ckey{};
    std::optional<ContentBuild> build;
    bool replace = alias_failed;
    if (store) {
        ckey = content_key_mono_gfx(p, *dev->ctx, sc_out.root_key, sc_out.vs_inputs, recorded_samplers);
        if (dev->gpl_cache)
            build.emplace(*dev->gpl_cache, ckey);
        if (!alias_failed) {
            std::vector<uint8_t> sc_bytes;
            std::vector<PipelineBinaryBlob> blobs;
            MonoGfxSidecar sc;
            std::string fail_why;
            if (store->lookup(ckey, sc_bytes, blobs)) {
                if (!decode_mono_gfx_sidecar(sc_bytes, sc)) {
                    fail_why = "sidecar decode failed";
                } else if (try_restore_from_sidecar(sc, blobs, fail_why)) {
                    out.ok = true;
                    out.restored = true;
                    out.in_cache = true;
                    out.persisted = alias_allowed ? aliases.put(*store, ckey) : true;
                    entry.prebuild_ok = out.persisted;
                    return out;
                }
                replace = true;
                record_restore_failure(dev, "MONO GFX", entry.identity, fail_why);
            } else if (store->contains(ckey)) {
                replace = true;
                record_restore_failure(dev, "MONO GFX", entry.identity, "corrupt content record");
            }
        }
    }

    std::string cwhy;
    std::vector<PipelineBinaryBlob> captured;
    bool driver_in_cache = false;
    const auto t_d0 = std::chrono::steady_clock::now();
    ScopedVkPipeline compiled{dev->ctx->device(),
                              dev->ctx->create_heap_graphics_pipeline(
                                  p, cwhy, dev->vk_cache, runtime_config().time_pipelines ? &driver_in_cache : nullptr,
                                  cname, store ? &captured : nullptr)};
    timing.driver += std::chrono::steady_clock::now() - t_d0;
    if (!compiled.handle)
        return refuse(cwhy);

    for (const auto& st : sc_out.stages)
        remember_fault_program(st.program_id, st.program_hash);
    bool persisted = !store;
    if (store) {
        if (dev->gpl_cache)
            ++dev->gpl_cache->binary_misses;
        if (!captured.empty()) {
            sc_out.samplers = std::move(recorded_samplers);
            SidecarWriter sw;
            encode_mono_gfx_sidecar(sc_out, sw);
            if (store->put(ckey, sw.data(), sw.size(), captured, replace))
                persisted = alias_allowed ? aliases.put(*store, ckey) : true;
        }
    } else {
        const auto t_s0 = std::chrono::steady_clock::now();
        save_pipeline_cache_now_and_then(dev);
        timing.save += std::chrono::steady_clock::now() - t_s0;
    }

    entry.root_key = sc_out.root_key;
    entry.vertex_bindings = vertex_bindings;
    if (!sc_out.declared_buffer_slots.empty())
        dev->ctx->set_pipeline_native_buffer_slots(&entry, sc_out.declared_buffer_slots);
    entry.rt_use.store(sc_out.rt_use, std::memory_order_release);
    entry.pipeline = compiled.release();
    entry.prebuild_ok = persisted;
    ++dev->pipelines_built;
    if (__builtin_expect(pgo_specialize_enabled() && desc.ps.present() && sc_out.has_ps_pgo_recipe, 0))
        pgo_register_graphics_non_gpl_pso(dev, &entry, desc, mesh, rect, sc_out.ps_pgo_recipe);

    out.ok = true;
    out.restored = false;
    out.in_cache = driver_in_cache;
    out.persisted = persisted;
    return out;
}

std::shared_ptr<PipelineEntry> build_graphics(XsDevice* dev, const GraphicsPipelineDesc& desc, uint64_t rip,
                                              bool record, std::string_view compile_name, uint64_t* out_desc_hash,
                                              bool allow_prune, GraphicsBuildMissInfo* out_miss) {
    if (out_miss)
        *out_miss = {};
    std::string id;
    for (auto [name, ref] : {std::pair{"VS", &desc.vs},
                             {"PS", &desc.ps},
                             {"DS", &desc.ds},
                             {"HS", &desc.hs},
                             {"GS", &desc.gs},
                             {"AS", &desc.as},
                             {"MS", &desc.ms}})
        if (ref->present())
            id += (id.empty() ? "" : ", ") + program_identity(name, *ref);
    // The description hash does not cover the root signature; a pipeline depends on its layout (the key), not on the
    // object: the store's key mixes it in, and the identity names it.
    const uint32_t gkey = root_key_of(desc.raw_root_signature);
    char groot[32];
    std::snprintf(groot, sizeof groot, " root key 0x%x", gkey);
    const uint64_t desc_hash = hash_graphics_pipeline_desc(desc);
    if (out_desc_hash)
        *out_desc_hash = desc_hash;
    auto entry = find_or_add(dev, graphics_entry_key(desc_hash, gkey, allow_prune), false, id + groot);
    std::call_once(entry->built, [&] {
        if (out_miss)
            out_miss->newly_built = true;
        entry->static_sample_mask = desc.vk_sample_mask;
        entry->has_ps = desc.ps.present();
        entry->stage_hash[0] = desc.ms.present() ? desc.ms.hash_fnv1a : (desc.vs.present() ? desc.vs.hash_fnv1a : 0);
        entry->stage_hash[1] = desc.ps.present() ? desc.ps.hash_fnv1a : 0;
        entry->stage_hash[2] = desc.gs.present() ? desc.gs.hash_fnv1a : 0;
        {
            // Decode each graphics stage's own PRIV/RTS0 root signature so UAV table scans use
            // the shader's actual Range C table extents rather than a Q38-shared ID3D12RootSignature cache object.
            bool all_stages_decoded = true;
            bool any_stage_present = false;
            const bool checking_active = __builtin_expect(rt_registry().checking_enabled(), 0);
            std::vector<RootLayout> checking_layouts;
            std::vector<RtPoolCheckingStage> checking_stages;
            if (checking_active)
                checking_layouts.reserve(7);
            TableUavSlots merged_uavs{};
            merged_uavs.known = true;
            bool merged_unbounded = false;
            bool merged_directly_indexed = false;
            bool merged_direct_uav_img = false;
            for (const ShaderProgramRef* ref : {&desc.vs, &desc.hs, &desc.ds, &desc.gs, &desc.ps, &desc.as, &desc.ms}) {
                if (!ref->present())
                    continue;
                any_stage_present = true;
                RootLayout own;
                const uint32_t payload_idx = (ref == &desc.vs && !desc.gs.present()) ? 1u : 0u;
                const bool has_own =
                    ref->guest_ptr && decode_translated_root_signature_blob(ref->guest_ptr, ref->size_bytes, own);
                if (checking_active) {
                    const RootLayout* rl_ptr = has_own ? &checking_layouts.emplace_back(own) : nullptr;
                    checking_stages.push_back({ref->guest_ptr, ref->size_bytes, payload_idx, rl_ptr});
                }
                if (!has_own) {
                    all_stages_decoded = false;
                    continue;
                }
                if ((own.flags & kRootHeapDirectlyIndexed) != 0) {
                    merged_directly_indexed = true;
                    bool fssm_direct_uav_img = true;
                    if (!decode_fssm_direct_uav_image_access(ref->guest_ptr, ref->size_bytes, payload_idx,
                                                             fssm_direct_uav_img) ||
                        fssm_direct_uav_img)
                        merged_direct_uav_img = true;
                }
                bool stage_unbounded = false;
                const TableUavSlots su =
                    filter_stage_table_uav_slots(own, ref->guest_ptr, ref->size_bytes, payload_idx, stage_unbounded);
                if (stage_unbounded || su.overflow)
                    merged_unbounded = true;
                for (uint32_t i = 0; i < su.runs; ++i) {
                    bool dup = false;
                    for (uint32_t j = 0; j < merged_uavs.runs; ++j) {
                        if (merged_uavs.run[j].parameter == su.run[i].parameter &&
                            merged_uavs.run[j].first == su.run[i].first &&
                            merged_uavs.run[j].count == su.run[i].count) {
                            dup = true;
                            break;
                        }
                    }
                    if (!dup) {
                        if (merged_uavs.runs < TableUavSlots::kMaxRuns)
                            merged_uavs.run[merged_uavs.runs++] = su.run[i];
                        else
                            merged_uavs.overflow = true;
                    }
                }
            }
            if (any_stage_present && all_stages_decoded) {
                entry->uav_slots = merged_uavs;
                entry->uav_has_unbounded = merged_unbounded || merged_uavs.overflow;
                entry->own_directly_indexed = merged_directly_indexed;
                entry->direct_uav_image_possible = merged_direct_uav_img;
            }
            if (checking_active && !checking_stages.empty())
                rt_pool_checking_register_pipeline_stages(entry.get(), checking_stages);
        }
        // --time-pipelines: one line per build (the translations, the driver's compile, the whole), for the
        // pipeline warm-up's distribution.
        const auto t_start = std::chrono::steady_clock::now();
        GraphicsBuildTiming timing{};
        struct Timed {
            const std::chrono::steady_clock::time_point& start;
            const GraphicsBuildTiming& timing;
            PipelineEntry& e;
            ~Timed() {
                FILE* f = runtime_config().log;
                if (!runtime_config().time_pipelines || !f)
                    return;
                using us = std::chrono::microseconds;
                const auto total = std::chrono::steady_clock::now() - start;
                std::fprintf(f,
                             "[pso86] total_us=%lld xlat_us=%lld driver_us=%lld save_us=%lld built=%d key=0x%016llx "
                             "code=0x%016llx spec=0x%016llx cached=%d %s\n",
                             static_cast<long long>(std::chrono::duration_cast<us>(total).count()),
                             static_cast<long long>(std::chrono::duration_cast<us>(timing.xlat).count()),
                             static_cast<long long>(std::chrono::duration_cast<us>(timing.driver).count()),
                             static_cast<long long>(std::chrono::duration_cast<us>(timing.save).count()),
                             e.pipeline != VK_NULL_HANDLE, static_cast<unsigned long long>(e.hash),
                             static_cast<unsigned long long>(timing.code_hash),
                             static_cast<unsigned long long>(timing.spec_hash), int(timing.in_cache),
                             e.identity.c_str());
            }
        } timed{t_start, timing, *entry};
        const bool rect = desc.d3d_topology_type == kConsoleRectListType;
        entry->topology_type = desc.d3d_topology_type;
        auto is_unorm_or_srgb_format = [](VkFormat fmt) noexcept {
            switch (fmt) {
            case VK_FORMAT_R8_UNORM:
            case VK_FORMAT_R8G8_UNORM:
            case VK_FORMAT_R8G8B8A8_UNORM:
            case VK_FORMAT_R8G8B8A8_SRGB:
            case VK_FORMAT_B8G8R8A8_UNORM:
            case VK_FORMAT_B8G8R8A8_SRGB:
            case VK_FORMAT_A2B10G10R10_UNORM_PACK32:
            case VK_FORMAT_A2R10G10B10_UNORM_PACK32:
            case VK_FORMAT_R16_UNORM:
            case VK_FORMAT_R16G16_UNORM:
            case VK_FORMAT_R16G16B16A16_UNORM:
            case VK_FORMAT_B5G6R5_UNORM_PACK16:
            case VK_FORMAT_A1R5G5B5_UNORM_PACK16:
            case VK_FORMAT_B5G5R5A1_UNORM_PACK16:
                return true;
            default:
                return false;
            }
        };
        auto factor_reads_dst = [](VkBlendFactor f, bool is_alpha) noexcept {
            switch (f) {
            case VK_BLEND_FACTOR_DST_COLOR:
            case VK_BLEND_FACTOR_ONE_MINUS_DST_COLOR:
            case VK_BLEND_FACTOR_DST_ALPHA:
            case VK_BLEND_FACTOR_ONE_MINUS_DST_ALPHA:
                return true;
            case VK_BLEND_FACTOR_SRC_ALPHA_SATURATE:
                return !is_alpha;
            default:
                return false;
            }
        };
        auto blend_reads_dst = [&](const VkPipelineColorBlendAttachmentState& b, VkFormat fmt,
                                   bool src_alpha_is_one) noexcept {
            if (b.colorWriteMask == 0)
                return false;
            if (desc.vk_blend_state.logicOpEnable != VK_FALSE) {
                const VkLogicOp op = desc.vk_blend_state.logicOp;
                return op != VK_LOGIC_OP_CLEAR && op != VK_LOGIC_OP_COPY && op != VK_LOGIC_OP_COPY_INVERTED &&
                       op != VK_LOGIC_OP_SET;
            }
            if (!b.blendEnable)
                return false;
            const bool unorm_dst = src_alpha_is_one && is_unorm_or_srgb_format(fmt);
            const bool writes_rgb =
                (b.colorWriteMask & (VK_COLOR_COMPONENT_R_BIT | VK_COLOR_COMPONENT_G_BIT | VK_COLOR_COMPONENT_B_BIT)) !=
                0u;
            if (writes_rgb) {
                if (b.colorBlendOp == VK_BLEND_OP_MIN || b.colorBlendOp == VK_BLEND_OP_MAX)
                    return true;
                if (factor_reads_dst(b.srcColorBlendFactor, false))
                    return true;
                const bool dst_zero = (b.dstColorBlendFactor == VK_BLEND_FACTOR_ZERO) ||
                                      (unorm_dst && b.dstColorBlendFactor == VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA);
                if (!dst_zero)
                    return true;
            }
            const bool writes_a = (b.colorWriteMask & VK_COLOR_COMPONENT_A_BIT) != 0u;
            if (writes_a) {
                if (b.alphaBlendOp == VK_BLEND_OP_MIN)
                    return true;
                if (b.alphaBlendOp == VK_BLEND_OP_MAX) {
                    // On UNORM/SRGB targets dst.a <= 1.0 and cannot be NaN, so max(1.0, dst.a) == 1.0.
                    if (!unorm_dst)
                        return true;
                } else {
                    if (factor_reads_dst(b.srcAlphaBlendFactor, true))
                        return true;
                    const bool dst_zero = (b.dstAlphaBlendFactor == VK_BLEND_FACTOR_ZERO) ||
                                          (unorm_dst && b.dstAlphaBlendFactor == VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA);
                    if (!dst_zero)
                        return true;
                }
            }
            return false;
        };
        entry->blend_mask = 0;
        entry->color_write_mask = 0;
        int ps_const_one_alpha_mask = -1;
        for (uint32_t i = 0; i < 8; ++i) {
            const VkPipelineColorBlendAttachmentState& ba = desc.vk_blend_attachments[i];
            if (ba.colorWriteMask != 0)
                entry->color_write_mask |= uint8_t(1u << i);
            const VkFormat fmt = (i < desc.vk_color_format_count) ? desc.vk_color_formats[i] : VK_FORMAT_UNDEFINED;
            bool reads = blend_reads_dst(ba, fmt, false);
            if (reads && desc.ps.present() && !blend_reads_dst(ba, fmt, true)) {
                if (ps_const_one_alpha_mask < 0)
                    ps_const_one_alpha_mask =
                        int(decode_ps_const_one_alpha_mrt_mask(desc.ps.guest_ptr, desc.ps.size_bytes, 0));
                if ((ps_const_one_alpha_mask & (1 << i)) != 0)
                    reads = false;
            }
            if (reads)
                entry->blend_mask |= uint8_t(1u << i);
        }
        const bool depth_can_fail = desc.vk_depth_stencil_state.depthTestEnable &&
                                    desc.vk_depth_stencil_state.depthCompareOp != VK_COMPARE_OP_ALWAYS;
        const bool depth_never = desc.vk_depth_stencil_state.depthTestEnable &&
                                 desc.vk_depth_stencil_state.depthCompareOp == VK_COMPARE_OP_NEVER;
        const bool depth_bounds = desc.vk_depth_stencil_state.depthBoundsTestEnable != VK_FALSE;
        entry->depth_reads = depth_can_fail || depth_bounds;
        entry->depth_writes = desc.vk_depth_stencil_state.depthWriteEnable && !depth_never;
        const bool stencil_on = desc.vk_depth_stencil_state.stencilTestEnable != VK_FALSE;
        // Points (1) and lines (2) are non-polygon primitives and always use front stencil state regardless of culling.
        const bool non_poly = desc.d3d_topology_type == 1u || desc.d3d_topology_type == 2u;
        const bool front_active = non_poly || (desc.vk_raster_state.cullMode & VK_CULL_MODE_FRONT_BIT) == 0;
        const bool back_active = !non_poly && (desc.vk_raster_state.cullMode & VK_CULL_MODE_BACK_BIT) == 0;
        auto stencil_op_rmw = [](VkStencilOp op) noexcept {
            return op != VK_STENCIL_OP_KEEP && op != VK_STENCIL_OP_REPLACE && op != VK_STENCIL_OP_ZERO;
        };
        auto face_reads = [&](const VkStencilOpState& f) noexcept {
            if (f.compareOp != VK_COMPARE_OP_ALWAYS && f.compareOp != VK_COMPARE_OP_NEVER &&
                (f.compareMask & 0xFFu) != 0u)
                return true;
            if ((f.writeMask & 0xFFu) == 0u)
                return false;
            if (f.compareOp != VK_COMPARE_OP_NEVER &&
                ((!depth_never && stencil_op_rmw(f.passOp)) ||
                 ((depth_can_fail || depth_bounds) && stencil_op_rmw(f.depthFailOp))))
                return true;
            if (f.compareOp != VK_COMPARE_OP_ALWAYS && stencil_op_rmw(f.failOp))
                return true;
            return false;
        };
        auto face_writes = [&](const VkStencilOpState& f) noexcept {
            if ((f.writeMask & 0xFFu) == 0u)
                return false;
            if (f.compareOp != VK_COMPARE_OP_NEVER &&
                ((!depth_never && f.passOp != VK_STENCIL_OP_KEEP) ||
                 ((depth_can_fail || depth_bounds) && f.depthFailOp != VK_STENCIL_OP_KEEP)))
                return true;
            if (f.compareOp != VK_COMPARE_OP_ALWAYS && f.failOp != VK_STENCIL_OP_KEEP)
                return true;
            return false;
        };
        const bool stencil_reads = stencil_on && ((front_active && face_reads(desc.vk_depth_stencil_state.front)) ||
                                                  (back_active && face_reads(desc.vk_depth_stencil_state.back)));
        const bool stencil_writes = stencil_on && ((front_active && face_writes(desc.vk_depth_stencil_state.front)) ||
                                                   (back_active && face_writes(desc.vk_depth_stencil_state.back)));
        entry->alias_rw_mask = uint32_t(entry->blend_mask) | (entry->depth_reads ? (1u << 8) : 0u) |
                               (uint32_t(entry->color_write_mask) << 9) | (entry->depth_writes ? (1u << 17) : 0u) |
                               (stencil_reads ? (1u << 18) : 0u) | (stencil_writes ? (1u << 19) : 0u);
        {
            const bool standin = desc.vk_depth_format == VK_FORMAT_D16_UNORM_S8_UINT && dev->ctx->d16s8_standin();
            PipelineDynamicState& ds = entry->dyn_state;
            ds.cull_mode = desc.vk_raster_state.cullMode;
            ds.front_face = desc.vk_raster_state.frontFace;
            ds.depth_bias_enable = desc.vk_raster_state.depthBiasEnable != VK_FALSE;
            ds.depth_bias_constant = desc.vk_raster_state.depthBiasConstantFactor * (standin ? 256.0f : 1.0f);
            ds.depth_bias_clamp = desc.vk_raster_state.depthBiasClamp;
            ds.depth_bias_slope = desc.vk_raster_state.depthBiasSlopeFactor;
            ds.depth_test_enable = desc.vk_depth_stencil_state.depthTestEnable != VK_FALSE;
            ds.depth_write_enable = desc.vk_depth_stencil_state.depthWriteEnable != VK_FALSE;
            ds.depth_compare_op = desc.vk_depth_stencil_state.depthCompareOp;
            ds.depth_bounds_test_enable = desc.vk_depth_stencil_state.depthBoundsTestEnable != VK_FALSE;
            ds.stencil_test_enable = desc.vk_depth_stencil_state.stencilTestEnable != VK_FALSE;
            ds.front_fail = desc.vk_depth_stencil_state.front.failOp;
            ds.front_pass = desc.vk_depth_stencil_state.front.passOp;
            ds.front_depth_fail = desc.vk_depth_stencil_state.front.depthFailOp;
            ds.front_compare = desc.vk_depth_stencil_state.front.compareOp;
            ds.back_fail = desc.vk_depth_stencil_state.back.failOp;
            ds.back_pass = desc.vk_depth_stencil_state.back.passOp;
            ds.back_depth_fail = desc.vk_depth_stencil_state.back.depthFailOp;
            ds.back_compare = desc.vk_depth_stencil_state.back.compareOp;
            ds.stencil_compare_mask = desc.vk_depth_stencil_state.front.compareMask;
            ds.stencil_write_mask = desc.vk_depth_stencil_state.front.writeMask;
        }
        {
            FoDynamicState& fo = entry->fo_dyn_state;
            fo.color_count = std::min<uint32_t>(desc.vk_color_format_count, 8u);
            fo.samples = desc.vk_multisample_state.rasterizationSamples;
            fo.sample_mask = desc.vk_sample_mask;
            fo.alpha_to_coverage =
                desc.ps.present() && fo.color_count > 0 && desc.vk_multisample_state.alphaToCoverageEnable != VK_FALSE;
            fo.logic_op_enable = desc.vk_blend_state.logicOpEnable != VK_FALSE;
            fo.logic_op = desc.vk_blend_state.logicOp;
            for (uint32_t i = 0; i < fo.color_count; ++i) {
                const VkFormat rfmt = dev->ctx->render_format(desc.vk_color_formats[i]);
                const VkPipelineColorBlendAttachmentState& ba = desc.vk_blend_attachments[i];
                const bool blend_on = ba.blendEnable != VK_FALSE && dev->ctx->format_supports_blend(rfmt);
                fo.blend_enable[i] = blend_on ? VK_TRUE : VK_FALSE;
                if (blend_on) {
                    fo.blend_equation[i] = {ba.srcColorBlendFactor, ba.dstColorBlendFactor, ba.colorBlendOp,
                                            ba.srcAlphaBlendFactor, ba.dstAlphaBlendFactor, ba.alphaBlendOp};
                } else {
                    fo.blend_equation[i] = {VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD,
                                            VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD};
                }
                fo.color_write_mask[i] = ba.colorWriteMask;
            }
            for (uint32_t i = fo.color_count; i < 8u; ++i) {
                fo.blend_enable[i] = VK_FALSE;
                fo.blend_equation[i] = {VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD,
                                        VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD};
                fo.color_write_mask[i] = 0u;
            }
        }
        if (rect) // the rect-list geometry stage, keyed by the vertex outputs (topology.h)
            id += ", rect list";
        entry->identity = id;
        auto refuse = [&](const std::string& why) {
            entry->refusal = "graphics pipeline (device slot 86) for " + id + ": " + why;
        };
        if (desc.vk_blend_state.logicOpEnable != VK_FALSE && !dev->ctx->logic_op()) {
            refuse("logicOp blend state requires VkPhysicalDeviceFeatures::logicOp");
            return;
        }
        for (uint32_t i = 0; i < std::min<uint32_t>(desc.vk_color_format_count, 8u); ++i) {
            const VkFormat rfmt = dev->ctx->render_format(desc.vk_color_formats[i]);
            if (rfmt == VK_FORMAT_E5B9G9R9_UFLOAT_PACK32) {
                const VkColorComponentFlags m = desc.vk_blend_attachments[i].colorWriteMask & 0xFu;
                if (m != 0u && m != 0xFu) {
                    refuse("partial colorWriteMask on native VK_FORMAT_E5B9G9R9_UFLOAT_PACK32 violates VUID-09116");
                    return;
                }
            }
        }
        // A mesh program takes the vertex program's place (q66: the game's stream builder 0x14086f090 retypes slot 1
        // to 0x18). The game ships no amplification program, so none is built.
        const bool mesh = desc.ms.present();
        const bool packet = dev->ctx->frame_capture().config().builds_graphics_packet(
            {entry->hash, desc.vs.hash_fnv1a, desc.ms.hash_fnv1a, desc.ps.hash_fnv1a, desc.as.hash_fnv1a,
             desc.gs.hash_fnv1a});
        HeapGraphicsPipeline p;
        if (desc.as.present() && __builtin_expect(is_program_passed_over(desc.as.hash_fnv1a), 0))
            return refuse(std::string("no translated GPU program for ") + program_identity("AS", desc.as) + ": " +
                          kPassOverRefusalMessage);
        if (desc.as.present())
            return refuse("an amplification program (subobject 0x17): the game ships none (q66), so the layer builds "
                          "no task stage");
        if (mesh) {
            if (desc.vs.present() || desc.hs.present() || desc.ds.present() || desc.gs.present())
                return refuse("a mesh program with a vertex, hull, domain or geometry program");
            if (rect)
                return refuse("a mesh program under topology type 0x13 (rect list), whose geometry stage follows a "
                              "vertex program");
            if (!dev->ctx->supports_mesh_shader())
                return refuse("a mesh program, and this device lacks VK_EXT_mesh_shader");
            entry->topology_type = 0;
            p.mesh = true;
        } else if (!desc.vs.present()) {
            return refuse("no vertex program");
        }
        if (!packet && dev->ctx->supports_gpl()) {
            build_graphics_gpl(dev, entry, desc, rip, record, compile_name, allow_prune, mesh, rect, timing, out_miss);
            return;
        }

        if (!packet && uses_monolithic_override(desc)) {
            // Non-GPL fallback for overridden graphics pipelines: defer materialization until first draw and persist
            // binaries in PipelineBinaryStore for fast warm restarts.
            VkPrimitiveTopology vi_topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
            if (!mesh) {
                switch (desc.d3d_topology_type) {
                case 1:
                    vi_topology = VK_PRIMITIVE_TOPOLOGY_POINT_LIST;
                    break;
                case 2:
                    vi_topology = VK_PRIMITIVE_TOPOLOGY_LINE_LIST;
                    break;
                case 3:
                case kConsoleRectListType:
                    vi_topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
                    break;
                case 4:
                    return refuse("patch lists (tessellation) are not built yet");
                default:
                    return refuse("topology type " + std::to_string(desc.d3d_topology_type));
                }
                if (desc.ib_strip_cut_value != 0) {
                    char cut[80];
                    std::snprintf(cut, sizeof cut, "an index strip-cut value (0x%x) is not built yet",
                                  desc.ib_strip_cut_value);
                    return refuse(cut);
                }
            }
            entry->mesh = mesh;
            auto saved = make_saved_graphics_desc(desc);
            saved->vi_topology = vi_topology;
            saved->desc_hash = desc_hash;
            saved->root_key = gkey;
            auto qmi = std::make_shared<PipelineEntry::QuadMaskGfxInfo>();
            qmi->is_gpl = false;
            qmi->mesh = mesh;
            qmi->vi_topology = vi_topology;
            qmi->non_gpl_desc = saved;
            entry->quad_mask_info = std::move(qmi);
            if (!record) {
                auto dlink = std::make_shared<DeferredGplLink>();
                dlink->mono = true;
                dlink->mono_rect = rect;
                dlink->mono_desc_hash = desc_hash;
                dlink->mono_root_key = gkey;
                dlink->mono_desc = std::move(saved);
                dlink->vi_topology = vi_topology;
                if (!compile_name.empty())
                    dlink->mono_compile_name.assign(compile_name);
                entry->deferred_gfx = std::move(dlink);
                entry->create_rip = rip;
                entry->compile_at_create = false;
                entry->gfx_deferred = true;
                if (dev->gpl_cache)
                    ++dev->gpl_cache->gfx_deferred;
                return;
            }
            const MonoGraphicsOutcome res =
                build_or_restore_mono_graphics(dev, *entry, desc, desc_hash, gkey, mesh, rect, vi_topology,
                                               compile_name, /*is_deferred=*/false, timing);
            if (!res.ok)
                return;
            timing.in_cache = res.in_cache;
            if (record && !entry->prebuild_ok)
                entry->refusal = "graphics pipeline (device slot 86) for " + entry->identity +
                                 ": pipeline binary was not persisted to PipelineBinaryStore";
            entry->ready.store(true, std::memory_order_release);
            return;
        }

        TranslationContext tc = make_translation_context(dev);
        struct Named {
            const char* name;
            const ShaderProgramRef* ref;
            ProgramStage stage;
            VkShaderStageFlagBits vk;
        };
        const Named order[5] = {mesh ? Named{"MS", &desc.ms, ProgramStage::Mesh, VK_SHADER_STAGE_MESH_BIT_EXT}
                                     : Named{"VS", &desc.vs, ProgramStage::Vertex, VK_SHADER_STAGE_VERTEX_BIT},
                                {"HS", &desc.hs, ProgramStage::Hull, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT},
                                {"DS", &desc.ds, ProgramStage::Domain, VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT},
                                {"GS", &desc.gs, ProgramStage::Geometry, VK_SHADER_STAGE_GEOMETRY_BIT},
                                {"PS", &desc.ps, ProgramStage::Pixel, VK_SHADER_STAGE_FRAGMENT_BIT}};
        ProgramTranslation t[5];
        p.desc = &desc;
        for (int i = 0; i < 5; ++i) {
            const Named& n = order[i];
            if (!n.ref->present())
                continue;
            configure_stage_translation(tc, n.stage, vertex_translation_payload(mesh, desc.gs.present()), rect);
            tc.dual_src_blend = n.stage == ProgramStage::Pixel && blends_dual_source(desc);
            tc.full_precision_rt_mask = n.stage == ProgramStage::Pixel ? full_precision_rt_mask(desc) : uint8_t(0);
            const auto t_x0 = std::chrono::steady_clock::now();
            const bool found = find_translation(n.ref->hash_fnv1a, n.ref->guest_ptr, n.ref->size_bytes, tc, t[i]);
            timing.xlat += std::chrono::steady_clock::now() - t_x0;
            if (!found)
                return refuse(std::string("no translated GPU program for ") + program_identity(n.name, *n.ref) +
                              (t[i].refusal.empty() ? "" : ": " + t[i].refusal));
            if (t[i].stage != n.stage)
                return refuse(std::string("the translation of the ") + n.name + " is of another stage");
            if (t[i].needs_uniform_control_flow && !dev->ctx->supports_uniform_control_flow())
                return refuse(std::string("the translation of the ") + n.name +
                              " needs VK_KHR_shader_subgroup_uniform_control_flow, which this device lacks");
            if (t[i].needs_image_int64_atomics && !dev->ctx->supports_image_int64_atomics())
                return refuse(std::string("the translation of the ") + n.name +
                              " needs 64-bit image atomics (shaderImageInt64Atomics), which this device lacks");
            if (t[i].launch != LaunchLayout::RootRegisters)
                return refuse(std::string("the translation of the ") + n.name +
                              " reads a root table (only the builder's compute programs do)");
            if (n.stage == ProgramStage::Mesh)
                if (const std::string why = mesh_limits_refusal(t[i], dev->ctx->mesh_limits()); !why.empty())
                    return refuse(why);
            guard_sw_bvh_fallback_under_elision(dev->ctx, t[i].sw_bvh_fallback, n.ref->hash_fnv1a, t[i].program_id,
                                                n.name);
            p.stages[p.stage_count++] = {n.vk,
                                         &t[i].spirv,
                                         &t[i].specialisation,
                                         n.stage == ProgramStage::Mesh && t[i].full_subgroups,
                                         n.stage == ProgramStage::Mesh ? t[i].required_subgroup_size : 0,
                                         t[i].native_abi};
            if (tc.rect_list_stage) { // the generated stage runs between the vertex and the pixel program
                if (desc.gs.present() || desc.hs.present())
                    return refuse("a rect list with its own geometry or tessellation stage");
                if (t[i].rect_stage.empty())
                    return refuse("topology type 0x13 (rect list), and the vertex program's translation did not hand "
                                  "back its rect-list stage");
                p.stages[p.stage_count++] = {
                    VK_SHADER_STAGE_GEOMETRY_BIT, &t[i].rect_stage, nullptr, false, 0, t[i].native_abi};
            }
        }
        // The set's root key is its vertex program's (q22: PS_Clear's own flags differ; the set takes VS_Clear's), or
        // its mesh program's.
        entry->root_key = t[0].root_key;
        std::string why;
        auto create = [&] {
            if (runtime_config().time_pipelines)
                for (uint32_t i = 0; i < p.stage_count; ++i) {
                    if (const auto* c = p.stages[i].spirv)
                        timing.code_hash = timing.code_hash * 31 + fnv1a(c->data(), c->size() * 4);
                    if (const auto* sp = p.stages[i].specialisation)
                        timing.spec_hash = timing.spec_hash * 31 + fnv1a(sp->data(), sp->size() * sizeof((*sp)[0]));
                }
            const auto t_d0 = std::chrono::steady_clock::now();
            const VkPipeline pipe = dev->ctx->create_heap_graphics_pipeline(
                p, why, dev->vk_cache, runtime_config().time_pipelines ? &timing.in_cache : nullptr,
                compile_name.empty() ? std::string_view(entry->identity) : compile_name);
            timing.driver += std::chrono::steady_clock::now() - t_d0;
            if (!pipe)
                return refuse(why);
            if (!record && out_miss)
                out_miss->non_gpl_compile = true;
            PipelineRtUse gfx_rt_use = PipelineRtUse::NoRt;
            for (uint32_t i = 0; i < p.stage_count; ++i)
                gfx_rt_use = combine_pipeline_rt_use(
                    gfx_rt_use, p.stages[i].spirv ? spirv_uses_ray_query(*p.stages[i].spirv) : PipelineRtUse::Unknown);
            entry->rt_use.store(gfx_rt_use, std::memory_order_release);
            entry->pipeline = pipe;
            {
                std::vector<DeclaredBufferSlot> merged;
                for (int i = 0; i < 5; ++i)
                    merge_declared_buffer_slots(merged, t[i].declared_buffer_slots);
                if (!merged.empty())
                    dev->ctx->set_pipeline_native_buffer_slots(entry.get(), merged);
            }
            if (packet) {
                auto saved = std::make_shared<GraphicsPacketPipeline>();
                saved->root_flags = desc.root_layout.flags;
                saved->bindings = p.bindings;
                saved->attributes = p.attributes;
                saved->raster = desc.vk_raster_state;
                saved->raster.pNext = nullptr;
                saved->multisample = desc.vk_multisample_state;
                saved->multisample.pNext = nullptr;
                saved->multisample.pSampleMask = nullptr;
                saved->sample_mask = desc.vk_sample_mask;
                saved->patch_control_points = p.patch_control_points;
                saved->logic_enable = desc.vk_blend_state.logicOpEnable;
                saved->logic_op = desc.vk_blend_state.logicOp;
                saved->depth_clip =
                    dev->ctx->depth_clip_enable_enabled() ? int(desc.d3d_rasterizer.depth_clip_enable != 0) : -1;
                if (saved->depth_clip >= 0)
                    saved->raster.depthClampEnable = VK_TRUE;
                saved->exact_depth_bias = dev->ctx->cmd_set_depth_bias2() != nullptr;
                saved->conservative_raster = desc.d3d_rasterizer.conservative_raster == 1;
                for (uint32_t i = 0; i < desc.vk_color_format_count; ++i) {
                    auto blend = desc.vk_blend_attachments[i];
                    if (!dev->ctx->format_supports_blend(dev->ctx->render_format(desc.vk_color_formats[i])))
                        blend.blendEnable = VK_FALSE;
                    saved->blends.push_back(blend);
                }
                saved->used_slots.known = true;
                for (const auto& stage : std::span(p.stages, p.stage_count)) {
                    const auto it = std::ranges::find_if(
                        order, [&](const auto& n) { return n.vk == stage.stage && n.ref->present(); });
                    const bool generated = it == std::end(order);
                    const auto* code = stage.spirv;
                    const auto* spec = stage.specialisation;
                    std::ostringstream description;
                    description << "key " << std::hex << entry->root_key << '\n';
                    RootLayout own;
                    if (!generated) {
                        const auto& translation = t[it - order];
                        for (const auto& [id, words] : translation.literal_sampler_words) {
                            description << "sampler " << std::dec << id << std::hex;
                            for (auto word : words)
                                description << ' ' << word;
                            description << '\n';
                        }
                        if (decode_translated_root_signature_blob(it->ref->guest_ptr, it->ref->size_bytes, own))
                            saved->root_flags |= own.flags & (kRootHeapDirectlyIndexed | kSamplerHeapDirectlyIndexed);
                        ShaderUsedTableSlots used;
                        const uint32_t payload = it->stage == ProgramStage::Vertex && !desc.gs.present() ? 1u : 0u;
                        if (decode_shader_used_table_slots(it->ref->guest_ptr, it->ref->size_bytes, payload, used)) {
                            saved->used_slots.dynamic_table_mask |= used.dynamic_table_mask;
                            for (const auto& slot : used.slots) {
                                const auto old = std::ranges::find_if(saved->used_slots.slots, [&](const auto& item) {
                                    return slot.slot == item.slot && slot.param == item.param;
                                });
                                if (old == saved->used_slots.slots.end())
                                    saved->used_slots.slots.push_back(slot);
                                else if (slot.resource_type == 3)
                                    old->resource_type = slot.resource_type;
                            }
                        } else
                            saved->used_slots.known = false;
                    }
                    saved->stages.push_back({stage.stage, generated ? 0 : it->ref->hash_fnv1a, *code, description.str(),
                                             spec ? *spec : std::vector<std::pair<uint32_t, uint32_t>>{},
                                             stage.required_subgroup_size, stage.full_subgroups, std::move(own)});
                    if (!generated) {
                        auto& captured = saved->stages.back();
                        const auto* bytes = static_cast<const uint8_t*>(it->ref->guest_ptr);
                        captured.container.assign(bytes, bytes + it->ref->size_bytes);
                        captured.payload = it->stage == ProgramStage::Vertex && !desc.gs.present() ? 1u : 0u;
                    }
                }
                std::ranges::sort(saved->used_slots.slots, {},
                                  [](const auto& s) { return std::pair(s.param, s.slot); });
                if (saved->root_flags & kRootHeapDirectlyIndexed) {
                    auto trace_pipeline = p;
                    std::vector<uint32_t> modules[6];
                    bool trace_ok = dev->ctx->native_buffer_caps().max_push_data_size >=
                                    xlat::kHeapTracePushOffset + sizeof(uint64_t);
                    std::string trace_why = trace_ok ? "" : "insufficient graphics push data for heap trace";
                    for (uint32_t i = 0; trace_ok && i < p.stage_count; ++i) {
                        modules[i] = *p.stages[i].spirv;
                        trace_ok = xlat::instrument_heap_trace(modules[i], xlat::kHeapTracePushOffset, trace_why);
                        trace_pipeline.stages[i].spirv = &modules[i];
                    }
                    if (trace_ok) {
                        entry->heap_trace = std::make_unique<PipelineEntry::HeapTracePipeline>();
                        entry->heap_trace->pipeline = dev->ctx->create_heap_graphics_pipeline(
                            trace_pipeline, trace_why, VK_NULL_HANDLE, nullptr, entry->identity);
                    }
                    if (!entry->heap_trace || !entry->heap_trace->pipeline) {
                        char quoted[512];
                        DIAG(gpu_vk_error, "operation=graphics_packet_trace text=%s",
                             diag::quote(quoted, sizeof quoted, trace_why.c_str()));
                    }
                }
                entry->graphics_packet = std::move(saved);
            }
            entry->prebuild_ok = true;
            entry->mesh = mesh;
            if (!record) {
                auto qmi = std::make_shared<PipelineEntry::QuadMaskGfxInfo>();
                qmi->is_gpl = false;
                qmi->mesh = mesh;
                qmi->vi_topology = p.topology;
                qmi->non_gpl_desc = make_saved_graphics_desc(desc);
                qmi->non_gpl_desc->vi_topology = p.topology;
                entry->quad_mask_info = std::move(qmi);
            }
            if (!packet && __builtin_expect(pgo_specialize_enabled() && desc.ps.present(), 0))
                pgo_register_graphics_non_gpl_pso(dev, entry.get(), desc, mesh, rect, recipe_from_translation(t[4]));
            entry->ready.store(true, std::memory_order_release);
            ++dev->pipelines_built;
            const auto t_s0 = std::chrono::steady_clock::now();
            save_pipeline_cache_now_and_then(dev);
            timing.save += std::chrono::steady_clock::now() - t_s0;
        };
        if (mesh) // it fetches its own vertices: no input layout, topology or strip cut applies (q66)
            return create();
        vertex_input_for(desc.input_elements, t[0].inputs, p.bindings, p.attributes, entry->vertex_bindings, why);
        if (!why.empty())
            return refuse(why);
        switch (desc.d3d_topology_type) {
        case 1:
            p.topology = VK_PRIMITIVE_TOPOLOGY_POINT_LIST;
            break;
        case 2:
            p.topology = VK_PRIMITIVE_TOPOLOGY_LINE_LIST;
            break;
        case 3:
        case kConsoleRectListType:
            p.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
            break;
        case 4:
            return refuse("patch lists (tessellation) are not built yet");
        default:
            return refuse("topology type " + std::to_string(desc.d3d_topology_type));
        }
        // D3D12's strip-cut value is primitive restart; no traced pipeline sets it, so it is
        // refused rather than dropped (a cut index would be drawn as a vertex).
        if (desc.ib_strip_cut_value != 0) {
            char cut[80];
            std::snprintf(cut, sizeof cut, "an index strip-cut value (0x%x) is not built yet", desc.ib_strip_cut_value);
            return refuse(cut);
        }
        create();
    });
    if (!entry->gfx_deferred && !entry->pipeline && !record)
        refused_at_creation(*entry, rip);
    return entry;
}

// Materializes a compute PipelineEntry from (1) prewarmed manifest pool, (2) PipelineBinaryStore, or
// (3) TranslationProvider + Vulkan compile. Used both by on-demand first-dispatch materialization and by offline
// prebuild.

} // namespace host::gfx::pipeline_detail
