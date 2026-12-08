// Native SDK ABI only. Device ownership, resource states and retirement live in Rust.
#include <vulkan/vulkan.h>
#include <initializer_list>
#include <cstdio>
#include "nvsdk_ngx_vk.h"
#include "nvsdk_ngx_helpers_vk.h"

namespace {
constexpr char project[] = "6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
constexpr auto feature = NVSDK_NGX_Feature_SuperSampling;
struct Paths {
    const wchar_t *data;
    const wchar_t *const *models;
    uint32_t count;
};
void NVSDK_CONV log_line(const char *msg, NVSDK_NGX_Logging_Level level, NVSDK_NGX_Feature source) {
    std::fprintf(stderr, "NGX[%d/%d] %s\n", int(source), int(level), msg ? msg : "");
}
NVSDK_NGX_FeatureCommonInfo common(const Paths &p) {
    NVSDK_NGX_FeatureCommonInfo ci{};
    ci.PathListInfo.Path = p.models;
    ci.PathListInfo.Length = p.count;
    return ci;
}
struct Image {
    VkImageView view;
    VkImage image;
    VkFormat format;
    uint32_t aspect, mip, layer, width, height;
};
struct Frame {
    uint32_t render[2];
    float jitter[2], scale[2], exposure, ms;
    int reset;
};
static_assert(sizeof(Paths) == 24 && sizeof(Image) == 40 && sizeof(Frame) == 36);
} // namespace

extern "C" {
uint32_t larp_sr_requirements(VkInstance instance, VkPhysicalDevice physical, const Paths *paths, bool device,
                              uint32_t *n, VkExtensionProperties **props) {
    auto ci = common(*paths);
    NVSDK_NGX_FeatureDiscoveryInfo discovery{};
    discovery.SDKVersion = NVSDK_NGX_Version_API;
    discovery.FeatureID = feature;
    discovery.Identifier.IdentifierType = NVSDK_NGX_Application_Identifier_Type_Project_Id;
    discovery.Identifier.v.ProjectDesc = {project, NVSDK_NGX_ENGINE_TYPE_CUSTOM, "1.0"};
    discovery.ApplicationDataPath = paths->data;
    discovery.FeatureInfo = &ci;
    return device ? NVSDK_NGX_VULKAN_GetFeatureDeviceExtensionRequirements(instance, physical, &discovery, n, props)
                  : NVSDK_NGX_VULKAN_GetFeatureInstanceExtensionRequirements(&discovery, n, props);
}
uint32_t larp_sr_init(VkInstance instance, VkPhysicalDevice physical, VkDevice device, PFN_vkGetInstanceProcAddr gipa,
                      PFN_vkGetDeviceProcAddr gdpa, const Paths *paths, int *capability, bool trace) {
    // One initialized runtime on the host device; Rust keeps the model paths
    // alive as long as this common information block is in use.
    static NVSDK_NGX_FeatureCommonInfo ci;
    ci = common(*paths);
    if (trace) {
        ci.LoggingInfo.LoggingCallback = log_line;
        ci.LoggingInfo.MinimumLoggingLevel = NVSDK_NGX_LOGGING_LEVEL_VERBOSE;
    }
    auto r = NVSDK_NGX_VULKAN_Init_with_ProjectID(project, NVSDK_NGX_ENGINE_TYPE_CUSTOM, "1.0", paths->data, instance,
                                                  physical, device, gipa, gdpa, &ci);
    if (NVSDK_NGX_FAILED(r))
        return r;
    NVSDK_NGX_Parameter *caps = nullptr;
    r = NVSDK_NGX_VULKAN_GetCapabilityParameters(&caps);
    if (!NVSDK_NGX_FAILED(r) && caps) {
        caps->Get(NVSDK_NGX_Parameter_SuperSampling_NeedsUpdatedDriver, &capability[1]);
        caps->Get(NVSDK_NGX_Parameter_SuperSampling_FeatureInitResult, &capability[2]);
        r = caps->Get(NVSDK_NGX_Parameter_SuperSampling_Available, &capability[0]);
        auto destroyed = NVSDK_NGX_VULKAN_DestroyParameters(caps);
        if (NVSDK_NGX_SUCCEED(r))
            r = destroyed;
    } else if (NVSDK_NGX_SUCCEED(r))
        r = NVSDK_NGX_Result_Fail;
    if (NVSDK_NGX_FAILED(r))
        NVSDK_NGX_VULKAN_Shutdown1(device);
    return r;
}
void larp_sr_shutdown(VkDevice device) { NVSDK_NGX_VULKAN_Shutdown1(device); }
uint32_t larp_sr_create(VkDevice device, VkCommandBuffer cmd, const uint32_t *render, const uint32_t *output,
                        int quality, int flags, unsigned preset, NVSDK_NGX_Handle **handle,
                        NVSDK_NGX_Parameter **params) {
    auto r = NVSDK_NGX_VULKAN_AllocateParameters(params);
    if (NVSDK_NGX_FAILED(r))
        return r;
    if (!*params)
        return NVSDK_NGX_Result_Fail;
    for (auto k :
         {NVSDK_NGX_Parameter_DLSS_Hint_Render_Preset_DLAA, NVSDK_NGX_Parameter_DLSS_Hint_Render_Preset_Quality,
          NVSDK_NGX_Parameter_DLSS_Hint_Render_Preset_Balanced, NVSDK_NGX_Parameter_DLSS_Hint_Render_Preset_Performance,
          NVSDK_NGX_Parameter_DLSS_Hint_Render_Preset_UltraPerformance,
          NVSDK_NGX_Parameter_DLSS_Hint_Render_Preset_UltraQuality})
        (*params)->Set(k, preset);
    (*params)->Set(NVSDK_NGX_Parameter_FreeMemOnReleaseFeature, 1);
    NVSDK_NGX_DLSS_Create_Params cp{};
    cp.Feature.InWidth = render[0];
    cp.Feature.InHeight = render[1];
    cp.Feature.InTargetWidth = output[0];
    cp.Feature.InTargetHeight = output[1];
    cp.Feature.InPerfQualityValue = NVSDK_NGX_PerfQuality_Value(quality);
    cp.InFeatureCreateFlags = flags;
    return NGX_VULKAN_CREATE_DLSS_EXT1(device, cmd, 1, 1, handle, *params, &cp);
}
uint32_t larp_sr_eval(VkCommandBuffer cmd, NVSDK_NGX_Handle *handle, NVSDK_NGX_Parameter *params, const Image *images,
                      const Frame *f) {
    NVSDK_NGX_Resource_VK resources[5]{};
    for (int i = 0; i != 5; ++i) {
        const auto &im = images[i];
        if (im.view)
            resources[i] = NVSDK_NGX_Create_ImageView_Resource_VK(
                im.view, im.image, {im.aspect, im.mip, 1, im.layer, 1}, im.format, im.width, im.height, i == 3);
    }
    NVSDK_NGX_VK_DLSS_Eval_Params ep{};
    ep.Feature.pInColor = &resources[0];
    ep.pInDepth = &resources[1];
    ep.pInMotionVectors = &resources[2];
    ep.Feature.pInOutput = &resources[3];
    ep.pInExposureTexture = images[4].view ? &resources[4] : nullptr;
    ep.InRenderSubrectDimensions = {f->render[0], f->render[1]};
    ep.InReset = f->reset;
    ep.InJitterOffsetX = f->jitter[0];
    ep.InJitterOffsetY = f->jitter[1];
    ep.InMVScaleX = f->scale[0];
    ep.InMVScaleY = f->scale[1];
    ep.InPreExposure = f->exposure;
    ep.InExposureScale = 1.f;
    ep.InFrameTimeDeltaInMsec = f->ms;
    return NGX_VULKAN_EVALUATE_DLSS_EXT(cmd, handle, params, &ep);
}
uint32_t larp_sr_release(NVSDK_NGX_Handle *handle, NVSDK_NGX_Parameter *params) {
    auto r = handle ? NVSDK_NGX_VULKAN_ReleaseFeature(handle) : NVSDK_NGX_Result_Success;
    auto p = params ? NVSDK_NGX_VULKAN_DestroyParameters(params) : NVSDK_NGX_Result_Success;
    return NVSDK_NGX_FAILED(r) ? r : p;
}
}
