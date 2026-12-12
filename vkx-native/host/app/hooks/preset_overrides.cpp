#include "preset_overrides.h"

#include <cstring>

extern "C" {
void host_preset_overrides_stub();
uint64_t g_preset_overrides_deserialize_fn = 0;
uint64_t g_preset_overrides_after_jmp = 0;
}

namespace host::app {

namespace {

PresetOverrideConfig g_cfg{};

template <typename T> void write_field(uint8_t* base, size_t offset, T value) noexcept {
    std::memcpy(base + offset, &value, sizeof(T));
}

bool parse_quality_level(std::string_view s, int32_t& out) noexcept {
    if (s == "low") {
        out = static_cast<int32_t>(QualityLevel::Low);
        return true;
    }
    if (s == "medium") {
        out = static_cast<int32_t>(QualityLevel::Medium);
        return true;
    }
    if (s == "high") {
        out = static_cast<int32_t>(QualityLevel::High);
        return true;
    }
    if (s == "ultra") {
        out = static_cast<int32_t>(QualityLevel::Ultra);
        return true;
    }
    return false;
}

bool is_set(std::string_view s) noexcept {
    return !s.empty() && s != "preset";
}

} // namespace

uint32_t preset_overrides_base_key(std::string_view preset) noexcept {
    if (preset == "high" || preset == "very_high" || preset == "ultra" || preset == "ps5_pro")
        return 0xCAFEBABEu;
    if (preset == "low" || preset == "series_s")
        return 0xDEADBEEFu;
    if (preset == "safe_mode")
        return 0x7C3F7B63u;
    return 0xBEEFBABEu; // medium (Xbox Series X baseline)
}

bool interface_plane_wanted(uint32_t display_width, uint32_t display_height) noexcept {
    return display_width > 0u && display_height > 0u &&
           !(display_width == kInterfacePlaneWidth && display_height == kInterfacePlaneHeight);
}

uint32_t interface_plane_ui_pool_bytes(uint32_t display_width, uint32_t display_height) noexcept {
    auto tiled = [](uint64_t w, uint64_t h) { return ((w + 127u) / 128u) * ((h + 127u) / 128u) * 65536u; };
    const uint64_t bytes = 2u * tiled(kInterfacePlaneWidth, kInterfacePlaneHeight) +
                           2u * tiled(display_width, display_height);
    constexpr uint64_t kAlign = 2u << 20;
    return static_cast<uint32_t>((bytes + kAlign - 1u) / kAlign * kAlign);
}

bool preset_overrides_needed(const PresetOverrideConfig& cfg) noexcept {
    return (cfg.display_width > 0 && cfg.display_height > 0) || cfg.fps_limit > 0 || cfg.preset == "very_high" ||
           cfg.preset == "ultra" || is_set(cfg.gi_quality) || is_set(cfg.shadow_quality) || is_set(cfg.rt_shadows) ||
           is_set(cfg.reflection_quality) || is_set(cfg.hair_quality) || is_set(cfg.tessellation) ||
           is_set(cfg.volumetrics_quality) || is_set(cfg.bvh_quality) || is_set(cfg.texture_quality) ||
           is_set(cfg.terrain_quality) || is_set(cfg.tree_quality) || is_set(cfg.grass_quality) ||
           is_set(cfg.water_quality) || is_set(cfg.particle_quality) || is_set(cfg.population_density) ||
           is_set(cfg.ai_quality) || is_set(cfg.physics_quality) || is_set(cfg.motion_blur) || is_set(cfg.sharpen) ||
           cfg.lod_scale > 0;
}

void preset_overrides_configure(const PresetOverrideConfig& cfg) {
    g_cfg = cfg;
}

void preset_overrides_apply_to_struct(uint8_t* fw_settings, const PresetOverrideConfig& cfg) noexcept {
    if (!fw_settings)
        return;

    using namespace fw_settings_offset;
    constexpr int32_t kHigh = static_cast<int32_t>(QualityLevel::High);
    constexpr int32_t kUltra = static_cast<int32_t>(QualityLevel::Ultra);

    if (cfg.preset == "very_high") {
        write_field<int32_t>(fw_settings, kReflectionQuality, kHigh);
        write_field<uint8_t>(fw_settings, kMotionBlur, 0);
        write_field<float>(fw_settings, kMotionBlurScale, 0.0f);
    } else if (cfg.preset == "ultra") {
        // Every field below is runtime-consumer verified in title.exe.
        write_field<int32_t>(fw_settings, kReflectionQuality, kHigh);
        write_field<int32_t>(fw_settings, kAmbientLightingQuality, kUltra);
        write_field<int32_t>(fw_settings, kSubsurfaceScatterQuality, kHigh);
        write_field<int32_t>(fw_settings, kDeepSurfaceQuality, kUltra);
        write_field<int32_t>(fw_settings, kAlphaTransmission, kUltra);
        write_field<int32_t>(fw_settings, kDecalQuality, kUltra);
        write_field<int32_t>(fw_settings, kParticleQuality, kHigh);
        write_field<int32_t>(fw_settings, kTessellation, kUltra);
        write_field<int32_t>(fw_settings, kHairQuality, kUltra);

        write_field<float>(fw_settings, kDirectionalScreenSpaceShadowQuality, 1.0f);
        write_field<float>(fw_settings, kWorldHeightShadowQuality, 1.0f);
        write_field<uint8_t>(fw_settings, kShadowLongShadows, 1);
        write_field<uint8_t>(fw_settings, kShadowParticleShadows, 1);
        write_field<int32_t>(fw_settings, kShadowSoftShadows, kUltra);
        write_field<int32_t>(fw_settings, kHairGpuMemoryBudget, kUltra);
        write_field<int32_t>(fw_settings, kFurDisplayQuality, kUltra);
        write_field<int32_t>(fw_settings, kVolumetricsLightingQuality, kUltra);
        write_field<int32_t>(fw_settings, kVolumetricsRaymarchQuality, kUltra);
        write_field<uint8_t>(fw_settings, kVolumetricsRaymarchResUnclamped, 1);
        write_field<int32_t>(fw_settings, kTerrainQuality, kHigh);
        write_field<int32_t>(fw_settings, kTreeQuality, kUltra);
        write_field<uint8_t>(fw_settings, kTreeTessellationEnabled, 1);
        write_field<int32_t>(fw_settings, kImposterQuality, kUltra);
        write_field<int32_t>(fw_settings, kWaterTessellationQuality, kUltra);
        write_field<int32_t>(fw_settings, kTimecycleQuality, kUltra);
        write_field<int32_t>(fw_settings, kTextureStreamingQuality, kUltra);
        write_field<int32_t>(fw_settings, kMaxTexUpgradesPerFrame, 16);
        write_field<int32_t>(fw_settings, kVehicleHDCount, 4);
        write_field<float>(fw_settings, kLodScale, 1.25f);
        write_field<uint8_t>(fw_settings, kMotionBlur, 0);
        write_field<float>(fw_settings, kMotionBlurScale, 0.0f);
    }

    if (cfg.display_width > 0 && cfg.display_height > 0) {
        write_field<uint32_t>(fw_settings, kResolutionWidth, cfg.display_width);
        write_field<uint32_t>(fw_settings, kResolutionHeight, cfg.display_height);
        // The interface on a 3840x2160 plane of its own (interface_plane_wanted); at 3840x2160 into the picture.
        const bool plane = cfg.interface_plane && interface_plane_wanted(cfg.display_width, cfg.display_height);
        write_field<uint8_t>(fw_settings, kUiOverlay, plane ? 1 : 0);
        if (plane) {
            write_field<uint32_t>(fw_settings, kUiOverlayWidth, kInterfacePlaneWidth);
            write_field<uint32_t>(fw_settings, kUiOverlayHeight, kInterfacePlaneHeight);
        }
    }

    if (cfg.fps_limit > 0) {
        write_field<uint32_t>(fw_settings, kFrameRateLimit, cfg.fps_limit);
    }

    // Individual PC graphics overrides (always take precedence over the base preset).
    int32_t q = 0;
    if (parse_quality_level(cfg.gi_quality, q))
        write_field<int32_t>(fw_settings, kGlobalIlluminationQuality, q);
    if (parse_quality_level(cfg.shadow_quality, q)) {
        write_field<int32_t>(fw_settings, kDirectionalShadowQuality, q);
        write_field<int32_t>(fw_settings, kLocalShadowQuality, q);
        write_field<int32_t>(fw_settings, kShadowSoftShadows, q);
        write_field<int32_t>(fw_settings, kShadowAlphaQuality, q);
        write_field<uint8_t>(fw_settings, kShadowAlphaTinted,
                             q >= static_cast<int32_t>(QualityLevel::Medium) ? 1u : 0u);
        write_field<uint8_t>(fw_settings, kShadowLongShadows, q >= kHigh ? 1u : 0u);
        write_field<uint8_t>(fw_settings, kShadowParticleShadows, q >= kHigh ? 1u : 0u);
        write_field<int32_t>(fw_settings, kTerrainShadowQuality, q);
    }
    if (cfg.rt_shadows == "off") {
        // Verified at 0x140cc38a0 / 0x145b28110: GRAPHICS_QUALITY_LOW (0) disables RT shadows.
        const int32_t low = static_cast<int32_t>(QualityLevel::Low);
        write_field<int32_t>(fw_settings, kRtDirectionalShadows, low);
        write_field<int32_t>(fw_settings, kRtLocalShadows, low);
        write_field<uint8_t>(fw_settings, kRtLodLightShadows, 0);
        write_field<uint8_t>(fw_settings, kRtDynamicShadows, 0);
        // PS5 Pro-based presets (high/very_high/ultra) set raster shadows to Low because RT shadows replace them.
        // If the user disables RT shadows without explicitly setting shadow_quality, restore High raster shadows.
        if (!is_set(cfg.shadow_quality) && preset_overrides_base_key(cfg.preset) == 0xCAFEBABEu) {
            write_field<int32_t>(fw_settings, kDirectionalShadowQuality, kHigh);
            write_field<int32_t>(fw_settings, kLocalShadowQuality, kHigh);
        }
    } else if (parse_quality_level(cfg.rt_shadows, q)) {
        write_field<int32_t>(fw_settings, kRtDirectionalShadows, q);
        write_field<int32_t>(fw_settings, kRtLocalShadows, q);
        const uint8_t on = q > static_cast<int32_t>(QualityLevel::Low) ? 1u : 0u;
        write_field<uint8_t>(fw_settings, kRtLodLightShadows, on);
        write_field<uint8_t>(fw_settings, kRtDynamicShadows, on);
    }
    if (parse_quality_level(cfg.reflection_quality, q))
        write_field<int32_t>(fw_settings, kReflectionQuality, q);
    if (parse_quality_level(cfg.hair_quality, q)) {
        write_field<int32_t>(fw_settings, kHairQuality, q);
        write_field<int32_t>(fw_settings, kHairGpuMemoryBudget, q);
        write_field<int32_t>(fw_settings, kHairSimulationQuality, q);
        write_field<int32_t>(fw_settings, kFurDisplayQuality, q);
    }
    if (parse_quality_level(cfg.tessellation, q))
        write_field<int32_t>(fw_settings, kTessellation, q);
    if (parse_quality_level(cfg.volumetrics_quality, q)) {
        write_field<int32_t>(fw_settings, kVolumetricsQuality, q);
        write_field<int32_t>(fw_settings, kVolumetricsLightingQuality, q);
        write_field<int32_t>(fw_settings, kVolumetricsRaymarchQuality, q);
    }
    if (parse_quality_level(cfg.bvh_quality, q))
        write_field<int32_t>(fw_settings, kBvhQuality, q);
    if (parse_quality_level(cfg.texture_quality, q)) {
        write_field<int32_t>(fw_settings, kTextureQuality, q);
        write_field<int32_t>(fw_settings, kTextureStreamingQuality, q);
        write_field<int32_t>(fw_settings, kPedMaxTextureQuality, q);
        write_field<int32_t>(fw_settings, kVehicleMaxTextureQuality, q);
        write_field<int32_t>(fw_settings, kWeaponMaxTextureQuality, q);
        write_field<int32_t>(fw_settings, kTimecycleQuality, q);
    }
    if (parse_quality_level(cfg.terrain_quality, q))
        write_field<int32_t>(fw_settings, kTerrainQuality, q);
    if (parse_quality_level(cfg.tree_quality, q)) {
        write_field<int32_t>(fw_settings, kTreeQuality, q);
        write_field<int32_t>(fw_settings, kImposterQuality, q);
        write_field<uint8_t>(fw_settings, kTreeTessellationEnabled,
                             q >= static_cast<int32_t>(QualityLevel::High) ? 1u : 0u);
    }
    if (parse_quality_level(cfg.grass_quality, q)) {
        write_field<int32_t>(fw_settings, kShadowGrassShadows, q);
        const float glod = q == 0 ? 0.8f : q == 1 ? 1.0f : q == 2 ? 1.25f : 1.5f;
        write_field<float>(fw_settings, kGrassLod, glod);
    }
    if (parse_quality_level(cfg.water_quality, q)) {
        write_field<int32_t>(fw_settings, kWaterQuality, q);
        write_field<int32_t>(fw_settings, kWaterSimulationQuality, q);
        write_field<int32_t>(fw_settings, kWaterSurfaceWaveSimQuality, q);
        write_field<int32_t>(fw_settings, kWaterTessellationQuality, q);
    }
    if (parse_quality_level(cfg.particle_quality, q)) {
        write_field<int32_t>(fw_settings, kParticleQuality, q);
        write_field<int32_t>(fw_settings, kParticleLightingQuality, q);
    }
    if (parse_quality_level(cfg.population_density, q)) {
        write_field<int32_t>(fw_settings, kPedDensity, q);
        write_field<int32_t>(fw_settings, kVehicleDensity, q);
    }
    if (parse_quality_level(cfg.ai_quality, q)) {
        write_field<int32_t>(fw_settings, kAiBehavior, q);
        write_field<int32_t>(fw_settings, kAiComponents, q);
        write_field<int32_t>(fw_settings, kAiMotion, q);
        write_field<int32_t>(fw_settings, kAiTimeslicing, q);
    }
    if (parse_quality_level(cfg.physics_quality, q))
        write_field<int32_t>(fw_settings, kPhysicsQuality, q);
    if (cfg.motion_blur == "off") {
        write_field<uint8_t>(fw_settings, kMotionBlur, 0);
        write_field<float>(fw_settings, kMotionBlurScale, 0.0f);
    } else if (cfg.motion_blur == "on") {
        write_field<uint8_t>(fw_settings, kMotionBlur, 1);
        write_field<float>(fw_settings, kMotionBlurScale, 1.0f);
    }
    if (cfg.sharpen == "off")
        write_field<uint8_t>(fw_settings, kSharpenEnabled, 0);
    else if (cfg.sharpen == "on")
        write_field<uint8_t>(fw_settings, kSharpenEnabled, 1);
    if (cfg.lod_scale > 0)
        write_field<float>(fw_settings, kLodScale, static_cast<float>(cfg.lod_scale) / 100.0f);
}

void* preset_overrides_stub_address() noexcept {
    return reinterpret_cast<void*>(&host_preset_overrides_stub);
}

bool preset_overrides_on_applied(const PatchSite& site, std::string& err) {
    uint64_t deserialize_fn = 0;
    uint64_t after_jmp = 0;
    if (!site.target("deserialize", deserialize_fn, err) || !site.target("after_jmp", after_jmp, err))
        return false;
    g_preset_overrides_deserialize_fn = deserialize_fn;
    g_preset_overrides_after_jmp = after_jmp;
    return true;
}

} // namespace host::app

extern "C" __attribute__((ms_abi)) void host_preset_overrides_on_applied(uint8_t* fw_settings) {
    host::app::preset_overrides_apply_to_struct(fw_settings, host::app::g_cfg);
}
