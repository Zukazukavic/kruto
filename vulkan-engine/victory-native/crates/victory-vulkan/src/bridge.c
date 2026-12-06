/* VIctory's compute binding ABI. Calls the MIT dxil-spirv C API. */
#include <dxil_spirv_c.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>

struct translation {
    unsigned char *bytes;
    size_t size;
    const char *unsupported;
    unsigned char roots[256];
    unsigned char fixed_samplers[256];
    unsigned char textures, samplers, buffers, uniform, set, writes;
    unsigned wave_min, wave_max, wave_preferred, local_size[3];
};

static dxil_spv_bool reject(struct translation *out, const char *kind)
{
    out->unsupported = kind;
    return DXIL_SPV_FALSE;
}

static int heap(const dxil_spv_d3d_binding *src)
{
    return src->register_space == UINT32_MAX && src->register_index == UINT32_MAX &&
           src->range_size == UINT32_MAX;
}

static dxil_spv_bool storage(struct translation *out, const dxil_spv_d3d_binding *src,
                             dxil_spv_vulkan_binding *dst, int writable)
{
    if (src->kind != DXIL_SPV_RESOURCE_KIND_RAW_BUFFER)
        return reject(out, writable ? "non-raw-uav" : "non-raw-srv");
    dst->set = out->set;
    dst->descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
    if (heap(src)) {
        out->buffers = 1;
        dst->bindless.use_heap = DXIL_SPV_TRUE;
        return DXIL_SPV_TRUE;
    }
    if (src->register_space == 1 && src->register_index < 256 && src->range_size == 1) {
        unsigned char kind = writable ? 2 : 1;
        if (out->roots[src->register_index] && out->roots[src->register_index] != kind)
            return reject(out, "conflicting-root-descriptor-types");
        out->roots[src->register_index] = kind;
        dst->binding = 1 + src->register_index;
        return DXIL_SPV_TRUE;
    }
    return reject(out, writable ? "uav-register" : "srv-register");
}

static dxil_spv_bool srv(void *ctx, const dxil_spv_d3d_binding *src, dxil_spv_srv_vulkan_binding *dst)
{
    memset(dst, 0, sizeof(*dst));
    if (heap(src) && (src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_1D || src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_2D ||
        src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_3D || src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE ||
        src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_1D_ARRAY || src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_ARRAY ||
        src->kind == DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE_ARRAY)) {
        struct translation *out = ctx;
        if (out->textures && out->textures != src->kind)
            return reject(ctx, "mixed-image-dimensions");
        out->textures = (unsigned char)src->kind;
        dst->buffer_binding.set = out->set;
        dst->buffer_binding.binding = 257;
        dst->buffer_binding.bindless.use_heap = DXIL_SPV_TRUE;
        return DXIL_SPV_TRUE;
    }
    return storage(ctx, src, &dst->buffer_binding, 0);
}

static dxil_spv_bool uav(void *ctx, const dxil_spv_uav_d3d_binding *src, dxil_spv_uav_vulkan_binding *dst)
{
    memset(dst, 0, sizeof(*dst));
    ((struct translation *)ctx)->writes = 1;
    if (src->has_counter)
        return reject(ctx, "uav-counter");
    return storage(ctx, &src->d3d_binding, &dst->buffer_binding, 1);
}

static dxil_spv_bool cbv(void *ctx, const dxil_spv_d3d_binding *src, dxil_spv_cbv_vulkan_binding *dst)
{
    memset(dst, 0, sizeof(*dst));
    struct translation *out = ctx;
    if (heap(src)) {
        out->buffers = 1;
        dst->vulkan.uniform_binding.set = out->set;
        dst->vulkan.uniform_binding.binding = 0;
        dst->vulkan.uniform_binding.bindless.use_heap = DXIL_SPV_TRUE;
        dst->vulkan.uniform_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
        return DXIL_SPV_TRUE;
    }
    if (src->register_space == 1 && src->register_index < 256 && src->range_size == 1) {
        if (out->roots[src->register_index] && out->roots[src->register_index] != 3)
            return reject(out, "conflicting-root-descriptor-types");
        out->roots[src->register_index] = 3;
        dst->vulkan.uniform_binding.set = out->set;
        dst->vulkan.uniform_binding.binding = 1 + src->register_index;
        dst->vulkan.uniform_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_UBO;
        return DXIL_SPV_TRUE;
    }
    if (src->register_space || src->register_index || src->range_size != 1)
        return reject(ctx, "cbv-register");
    if (((struct translation *)ctx)->uniform) {
        dst->push_constant = DXIL_SPV_FALSE;
        dst->vulkan.uniform_binding.set = ((struct translation *)ctx)->set;
        dst->vulkan.uniform_binding.binding = 259;
        dst->vulkan.uniform_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_UBO;
        return DXIL_SPV_TRUE;
    }
    dst->push_constant = DXIL_SPV_TRUE;
    return DXIL_SPV_TRUE;
}

static dxil_spv_bool sampler(void *ctx, const dxil_spv_d3d_binding *src, dxil_spv_vulkan_binding *dst)
{
    if (!heap(src)) {
        if (src->register_space == 0 && src->register_index < 256 && src->range_size == 1) {
            struct translation *out = ctx;
            out->fixed_samplers[src->register_index] = 1;
            memset(dst, 0, sizeof(*dst));
            dst->set = out->set;
            dst->binding = 300 + src->register_index;
            return DXIL_SPV_TRUE;
        }
        return reject(ctx, "sampler-binding");
    }
    ((struct translation *)ctx)->samplers = 1;
    memset(dst, 0, sizeof(*dst));
    dst->set = ((struct translation *)ctx)->set;
    dst->binding = 258;
    dst->bindless.use_heap = DXIL_SPV_TRUE;
    return DXIL_SPV_TRUE;
}

int victory_compile(const void *bytes, size_t len, unsigned push_words, struct translation *out)
{
    dxil_spv_parsed_blob blob = NULL;
    dxil_spv_converter converter = NULL;
    dxil_spv_compiled_spirv spirv = {0};
    dxil_spv_begin_thread_allocator_context();
    int result = dxil_spv_parse_dxil_blob(bytes, len, &blob);
    if (result) goto end;
    result = dxil_spv_create_converter(blob, &converter);
    if (result) goto end;
    dxil_spv_option_bindless_cbv_ssbo_emulation ssbo_cbv = {{DXIL_SPV_OPTION_BINDLESS_CBV_SSBO_EMULATION}, DXIL_SPV_TRUE};
    result = dxil_spv_converter_add_option(converter, &ssbo_cbv.base);
    if (result) goto end;
    dxil_spv_converter_set_srv_remapper(converter, srv, out);
    dxil_spv_converter_set_uav_remapper(converter, uav, out);
    dxil_spv_converter_set_cbv_remapper(converter, cbv, out);
    dxil_spv_converter_set_sampler_remapper(converter, sampler, out);
    dxil_spv_converter_set_root_constant_word_count(converter, out->uniform ? 0 : push_words);
    result = dxil_spv_converter_run(converter);
    if (result) goto end;
    /* The converter retries an unbounded register as a singleton when the
       first binding query fails. Only a failed conversion is a refusal. */
    out->unsupported = NULL;
    result = dxil_spv_converter_get_compute_wave_size_range(converter, &out->wave_min, &out->wave_max, &out->wave_preferred);
    if (result) goto end;
    dxil_spv_converter_get_compute_workgroup_dimensions(converter, &out->local_size[0], &out->local_size[1], &out->local_size[2]);
    result = dxil_spv_converter_get_compiled_spirv(converter, &spirv);
    if (result) goto end;
    out->bytes = malloc(spirv.size);
    if (!out->bytes) { result = DXIL_SPV_ERROR_OUT_OF_MEMORY; goto end; }
    memcpy(out->bytes, spirv.data, spirv.size);
    out->size = spirv.size;
end:
    if (converter) dxil_spv_converter_free(converter);
    if (blob) dxil_spv_parsed_blob_free(blob);
    dxil_spv_end_thread_allocator_context();
    return result;
}
