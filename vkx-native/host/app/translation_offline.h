#pragma once

// The translation provider's core without a device or a pipeline: what host/app translation.cpp in the shared port
// does for one program (build_xlat_input, the payload fallback, the refusal text with every operation the program
// lacks), against a fixed device profile instead of a gfx::TranslationContext. Phase 1's census and, later, the
// prepare pass use it; the run's provider (caching, overrides, device facts) comes with device start.

#include <cstdint>
#include <span>
#include <string>
#include <vector>

namespace vkx::xlat_offline {

// The device facts a translation depends on (the subset of gfx::TranslationContext with no pipeline in it).
struct DeviceProfile {
    const char* name = "portable";
    bool flushes_denormals = false;
    bool fma = false;
    bool float16 = false;
    bool float16_szinp = false;
    bool quad_divergent_implicit_lod = false;
    bool storage_8_16bit = false;
    bool native_ray_query = false;
    bool subgroup_partitioned = false;
    bool vulkan_memory_model = false;
    bool compute_shader_derivatives = false;
    // Extension and feature names this device enables (nullptr-terminated); a translation needing one it lacks is
    // refused by name, as the provider does.
    const char* const* enables = nullptr;
};

const DeviceProfile& portable_profile();
const DeviceProfile& nvidia_profile(); // the RTX 50 series as the provider configures it by default

struct Result {
    bool translated = false;
    int stage = -1;          // xlat::Stage, or -1 when refused before a description
    uint32_t payload = 0;    // the payload translated (1 falls back to 0 on a one-payload container)
    uint32_t instructions = 0;
    std::vector<uint32_t> spirv;
    // The description sidecar text of the translation (the shared port's xlat tool format_desc_sidecar, compact:
    // the key line, then leftovers, samplers, inputs, outputs, CBV and SSBO slots). Empty when refused.
    std::string desc;
    std::string reason;      // xlat reason name, or "device-lacks"
    uint32_t offset = 0;
    std::string detail;      // the provider's refusal text
    std::string needs;       // extensions and features the translation declares
};

// One container through the translator (thread-safe: one translator per calling thread).
Result translate(std::span<const uint8_t> container, uint64_t hash, uint32_t payload, const DeviceProfile& device);

// The number of FSSM payloads in a container (0 when it does not parse).
uint32_t payload_count(std::span<const uint8_t> container);

const char* stage_name(int stage);

} // namespace vkx::xlat_offline
