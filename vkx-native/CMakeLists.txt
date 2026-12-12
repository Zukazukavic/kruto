# vkx-native: our own build of the adapted renderer, translator and host core, as one static library (libvkx.a)
# behind the C ABI in abi/include/vkx.h. Written for this tree; none of the shared tree's build files or scripts run.
# Offline: every input is in this tree or a system package.
cmake_minimum_required(VERSION 3.20)
project(vkx_native LANGUAGES C CXX ASM)

if(NOT CMAKE_CXX_COMPILER_ID STREQUAL "Clang")
    # The sources use Clang's thread-safety attributes and its ms_abi code generation.
    message(FATAL_ERROR "configure with -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++")
endif()
if(NOT CMAKE_SYSTEM_NAME STREQUAL "Linux")
    message(FATAL_ERROR "vkx-native builds for Linux x86_64 only")
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON) # linked into a Rust binary
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

add_compile_options(-march=x86-64-v3 -O2 -g -Wall -Wextra -Wthread-safety -Wno-unused-parameter
                    -Wno-missing-field-initializers -Wno-unused-function -Wno-unused-variable)
add_compile_definitions(_GLIBCXX_ASSERTIONS)

option(VKX_WERROR "treat warnings as errors" OFF)
if(VKX_WERROR)
    add_compile_options(-Werror)
endif()

set(VKX_SOURCE_REVISION "unknown" CACHE STRING "source revision string for vkx_build_info")
set(VKX_DLSS_SDK_DIR "" CACHE PATH "NVIDIA DLSS SDK (include/nvsdk_ngx_vk.h, lib/Linux_x86_64/libnvsdk_ngx.a); empty: NGX stub")

find_package(Threads REQUIRED)
find_package(Vulkan REQUIRED)
find_package(ZLIB REQUIRED)
find_package(PkgConfig REQUIRED)
pkg_check_modules(SDL3 REQUIRED IMPORTED_TARGET sdl3)
pkg_check_modules(LIBZSTD REQUIRED IMPORTED_TARGET libzstd)
pkg_check_modules(LIBURING REQUIRED IMPORTED_TARGET liburing)
find_package(Python3 REQUIRED COMPONENTS Interpreter)
find_program(GLSLC glslc REQUIRED)

set(H ${CMAKE_CURRENT_SOURCE_DIR}/host)
set(G ${H}/gfx)
# Includes are written from host/ ("os/clock.h", "gfx/memory/gpu_memory.h"); the shim supplies win32/win32_api.h.
include_directories(${H} ${CMAKE_CURRENT_SOURCE_DIR}/shim)
# nativ64 makes the title's threads, TEBs and static TLS: the shared tree's thread gate (host/threads/guest_thread*.cpp,
# static_tls_linux.cpp) is replaced by shim/threads/guest_thread_nativ64.cpp, and the gate check reads %gs.
add_compile_definitions(VKX_NATIV64_THREADS=1)

# ---------------------------------------------------------------- host core
set(VKX_OS_SEAMS clock env fault file libc library lock mapped_file proc_info process self thread tree unwind vm wait watch)
set(VKX_OS_SOURCES ${H}/os/clock.cpp ${H}/os/thread.cpp ${H}/os/vm.cpp ${H}/os/io_ring_linux.cpp)
foreach(seam ${VKX_OS_SEAMS})
    list(APPEND VKX_OS_SOURCES ${H}/os/${seam}_linux.cpp)
endforeach()
add_library(vkx_os OBJECT ${VKX_OS_SOURCES})
target_link_libraries(vkx_os PUBLIC PkgConfig::LIBURING)

add_library(vkx_core OBJECT
    ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_mem.cpp
    ${H}/diag/diag.cpp ${H}/diag/frame_spec.cpp ${H}/diag/game_phases.cpp ${H}/diag/minidump.cpp
    ${H}/diag/timeline.cpp ${H}/diag/timeline_clock.cpp ${H}/diag/timeline_writer.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/shim/threads/guest_thread_nativ64.cpp
    ${H}/loader/import_registry.cpp ${H}/loader/pe_image.cpp
    ${H}/mem/xmem.cpp)
target_include_directories(vkx_core PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/abi ${CMAKE_CURRENT_SOURCE_DIR}/abi/include)
target_link_libraries(vkx_core PUBLIC Vulkan::Headers)

# ---------------------------------------------------------------- shader translator
set(ISA_GEN ${CMAKE_CURRENT_BINARY_DIR}/gen/isa_gen.h)
file(GLOB XLAT_LOWER_TABLES CONFIGURE_DEPENDS ${G}/translator/isa/lower/*.tsv)
list(SORT XLAT_LOWER_TABLES)
# gen_isa.py is the shared tree's table generator, reviewed and kept here as our copy: it reads the TSVs and writes
# one header, nothing else.
add_custom_command(
    OUTPUT ${ISA_GEN}
    COMMAND ${CMAKE_COMMAND} -E make_directory ${CMAKE_CURRENT_BINARY_DIR}/gen
    COMMAND ${Python3_EXECUTABLE} -I ${G}/translator/isa/gen_isa.py ${G}/translator/isa/isa.tsv
            ${G}/translator/isa/lower ${ISA_GEN}
    DEPENDS ${G}/translator/isa/gen_isa.py ${G}/translator/isa/isa.tsv ${XLAT_LOWER_TABLES}
    COMMENT "isa tables")
add_custom_target(vkx_isa DEPENDS ${ISA_GEN})

file(GLOB XLAT_EMIT_SOURCES CONFIGURE_DEPENDS ${G}/translator/src/emit/*.cpp)
file(GLOB XLAT_IR_SOURCES CONFIGURE_DEPENDS ${G}/translator/src/ir/*.cpp)
list(SORT XLAT_EMIT_SOURCES)
list(SORT XLAT_IR_SOURCES)
add_library(vkx_translator OBJECT
    ${G}/translator/src/cfg.cpp ${G}/translator/src/container.cpp ${G}/translator/src/decode.cpp
    ${G}/translator/src/parts.cpp ${G}/translator/src/print.cpp ${G}/translator/src/program.cpp
    ${G}/translator/src/translate.cpp ${XLAT_EMIT_SOURCES} ${XLAT_IR_SOURCES})
add_dependencies(vkx_translator vkx_isa)
target_include_directories(vkx_translator PRIVATE ${G}/translator/include ${G}/translator/src
                                                  ${CMAKE_CURRENT_BINARY_DIR}/gen)
target_link_libraries(vkx_translator PUBLIC Vulkan::Headers)

# The provider's translation core without a device (host/app/translation_offline.cpp): the census and prepare use it.
add_library(vkx_xlat_offline OBJECT ${H}/app/translation_offline.cpp)
add_dependencies(vkx_xlat_offline vkx_isa)
target_include_directories(vkx_xlat_offline PRIVATE ${G}/translator/include ${G}/translator/src
                                                    ${CMAKE_CURRENT_BINARY_DIR}/gen)

# The run's translation provider: the shared port's app/src/translation.cpp, translation_cache.cpp and the
# rt-local-shadows SPIR-V fix, with shim/app standing in for its run log and launch configuration.
# HOST_TRANSLATOR_DIGEST (build_stamp.h) is a digest of the translator's and the provider's sources, as theirs is.
file(GLOB_RECURSE VKX_XLAT_DIGEST_INPUTS CONFIGURE_DEPENDS ${G}/translator/src/*.cpp ${G}/translator/src/*.h
     ${G}/translator/include/*.h ${G}/translator/isa/*.tsv ${G}/translator/isa/lower/*.tsv)
list(APPEND VKX_XLAT_DIGEST_INPUTS ${H}/app/translation.cpp ${H}/app/translation_cache.cpp
     ${H}/app/rt_local_shadows_spirv.cpp)
list(SORT VKX_XLAT_DIGEST_INPUTS)
set(vkx_digest_text "")
foreach(f ${VKX_XLAT_DIGEST_INPUTS})
    file(SHA256 ${f} h)
    string(APPEND vkx_digest_text "${h}\n")
endforeach()
string(SHA256 vkx_digest "${vkx_digest_text}")
string(SUBSTRING ${vkx_digest} 0 16 vkx_digest16)
file(CONFIGURE OUTPUT ${CMAKE_CURRENT_BINARY_DIR}/gen/build_stamp.h CONTENT
     "#pragma once\n#define HOST_TRANSLATOR_DIGEST 0x${vkx_digest16}ULL\n#define HOST_TRANSLATOR_DIGEST_STR \"${vkx_digest16}\"\n")
add_library(vkx_app OBJECT ${H}/app/translation.cpp ${H}/app/translation_cache.cpp ${H}/app/rt_local_shadows_spirv.cpp
                           ${CMAKE_CURRENT_SOURCE_DIR}/shim/app/runlog.cpp)
add_dependencies(vkx_app vkx_isa)
target_include_directories(vkx_app PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/shim/app ${H}/app ${G}/translator/include
                                           ${G}/translator/src ${CMAKE_CURRENT_BINARY_DIR}/gen
                                           ${CMAKE_CURRENT_SOURCE_DIR}/abi ${CMAKE_CURRENT_SOURCE_DIR}/abi/include)
target_compile_definitions(vkx_app PRIVATE HOST_WITH_TRANSLATOR=1) # the shared CMake's VKX_WITH_TRANSLATOR switch
target_link_libraries(vkx_app PUBLIC Vulkan::Headers)

# The observation hooks (the shared port's handlers and stubs, host/app/hooks) for the patch rules vkx places through
# nativ64 (abi/vkx_hooks.cpp).
file(GLOB VKX_HOOK_SOURCES CONFIGURE_DEPENDS ${H}/app/hooks/*.cpp ${H}/app/hooks/*.S)
list(APPEND VKX_HOOK_SOURCES ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_hooks.cpp)
list(SORT VKX_HOOK_SOURCES)
add_library(vkx_hooks OBJECT ${VKX_HOOK_SOURCES})
add_dependencies(vkx_hooks vkx_isa)
target_include_directories(vkx_hooks PRIVATE ${H}/app/hooks ${CMAKE_CURRENT_SOURCE_DIR}/shim/app ${H}/app
                                             ${G}/translator/include ${CMAKE_CURRENT_SOURCE_DIR}/abi
                                             ${CMAKE_CURRENT_SOURCE_DIR}/abi/include)
target_link_libraries(vkx_hooks PUBLIC Vulkan::Headers PkgConfig::SDL3)

# ---------------------------------------------------------------- GPU memory and descriptors
file(GLOB VKX_GFX_MEMORY_SOURCES CONFIGURE_DEPENDS ${G}/memory/*.cpp)
add_library(vkx_gfx_memory OBJECT ${VKX_GFX_MEMORY_SOURCES})
target_link_libraries(vkx_gfx_memory PUBLIC Vulkan::Headers)

add_library(vkx_gfx_desc OBJECT ${G}/desc/root_signature.cpp ${G}/desc/pipeline_desc.cpp
                                ${G}/desc/hw_descriptors.cpp ${G}/desc/hw_descriptors_formats.cpp)
target_link_libraries(vkx_gfx_desc PUBLIC Vulkan::Headers)

# ---------------------------------------------------------------- the renderer
# The layer's own GLSL programs, compiled into it as SPIR-V words: (source, output, defines).
set(VKX_GLSL
    "frame_capture_refs.comp|frame_capture_refs_comp.inc|"
    "denormal_probe.comp|denormal_probe_comp.inc|"
    "dlss_rr_unpack.comp|dlss_rr_unpack_comp.inc|"
    "dlss_rr_reactive.comp|dlss_rr_reactive_comp.inc|"
    "dlss_color_sanitize.comp|dlss_color_sanitize_comp.inc|"
    "dlss_hdr_hudless.comp|dlss_hdr_hudless_comp.inc|"
    "dlss_nr_hdr_encode.comp|dlss_nr_hdr_encode_comp.inc|"
    "dlss_nr_hdr_decode.comp|dlss_nr_hdr_decode_comp.inc|"
    "rt_local_shadow_unpack.comp|rt_local_shadow_unpack_comp.inc|"
    "rt_local_shadow_tile_scan.comp|rt_local_shadow_tile_scan_comp.inc|"
    "rt_local_shadow_resolve.comp|rt_local_shadow_resolve_comp.inc|"
    "detile.comp|detile_comp.inc|"
    "detile.comp|detile_images_comp.inc|-DTO_IMAGES"
    "detile.comp|detile_images_heap_comp.inc|-DTO_IMAGES_HEAP"
    "twin_convert.vert|twin_convert_vert.inc|"
    "twin_convert.frag|twin_convert_to_depth_frag.inc|"
    "depth_copy.frag|depth_copy_frag.inc|"
    "depth_copy.frag|depth_copy_ms_frag.inc|-DMSAA"
    "depth_upscale.frag|depth_upscale_frag.inc|"
    "depth_copy_array.vert|depth_copy_array_vert.inc|"
    "depth_copy_array.frag|depth_copy_array_frag.inc|"
    "im_depth_downsample.frag|im_depth_downsample_m0_frag.inc|-DMODE=0"
    "im_depth_downsample.frag|im_depth_downsample_m1_frag.inc|-DMODE=1"
    "im_depth_downsample.frag|im_depth_downsample_m2_frag.inc|-DMODE=2"
    "im_depth_downsample.frag|im_depth_downsample_m3_frag.inc|-DMODE=3"
    "perf_hud.vert|perf_hud_vert.inc|"
    "perf_hud.frag|perf_hud_frag.inc|"
    "interface_plane.vert|interface_plane_vert.inc|"
    "interface_plane.frag|interface_plane_frag.inc|"
    "rt_patch_instances.comp|rt_patch_instances_comp.inc|"
    "rt_patch_instances.comp|rt_patch_instances_check_comp.inc|-DRT_CHECK_INVARIANTS"
    "rt_unpack_rage.comp|rt_unpack_rage_comp.inc|"
    "rt_unpack_rage_coalesced.comp|rt_unpack_rage_coalesced_comp.inc|"
    "indirect_args_prep.comp|indirect_args_prep_comp.inc|"
    "indirect_batch_prep.comp|indirect_batch_prep_comp.inc|")
set(VKX_GLSL_OUT)
foreach(entry ${VKX_GLSL})
    string(REPLACE "|" ";" parts "${entry}")
    list(GET parts 0 src)
    list(GET parts 1 out)
    list(LENGTH parts n)
    set(defs)
    if(n GREATER 2)
        list(GET parts 2 defs)
    endif()
    add_custom_command(
        OUTPUT ${CMAKE_CURRENT_BINARY_DIR}/glsl/${out}
        COMMAND ${CMAKE_COMMAND} -E make_directory ${CMAKE_CURRENT_BINARY_DIR}/glsl
        COMMAND ${GLSLC} --target-env=vulkan1.3 -O -mfmt=num ${defs} ${G}/${src} -o ${CMAKE_CURRENT_BINARY_DIR}/glsl/${out}
        DEPENDS ${G}/${src})
    list(APPEND VKX_GLSL_OUT ${CMAKE_CURRENT_BINARY_DIR}/glsl/${out})
endforeach()
add_custom_target(vkx_glsl DEPENDS ${VKX_GLSL_OUT})

file(GLOB VKX_GFX_SOURCES CONFIGURE_DEPENDS ${G}/*.cpp ${G}/textures/*.cpp)
list(REMOVE_ITEM VKX_GFX_SOURCES ${G}/vk_nvperf_sdk.cpp) # needs the Nsight Perf SDK
add_library(vkx_gfx OBJECT ${VKX_GFX_SOURCES} ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_gfx.cpp
    ${H}/app/shipped.cpp ${H}/app/shipped_fill.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_storage.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_hud.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_module.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/gen-empty/builtin_shader_overrides.S
    ${CMAKE_CURRENT_SOURCE_DIR}/gen-empty/dlss_rr_spatial_bypass_overrides.S)
add_dependencies(vkx_gfx vkx_glsl vkx_isa)
target_include_directories(vkx_gfx PRIVATE ${CMAKE_CURRENT_BINARY_DIR}/glsl ${CMAKE_CURRENT_SOURCE_DIR}/gen-empty
                                           ${G}/translator/include ${CMAKE_CURRENT_SOURCE_DIR}/abi
                                           ${CMAKE_CURRENT_SOURCE_DIR}/abi/include ${CMAKE_CURRENT_SOURCE_DIR}/shim/app
                                           ${H}/app)
target_compile_definitions(vkx_gfx PRIVATE HOST_GFX_NGX_PLATFORM="Linux_x86_64" HOST_GFX_HAVE_NVPERF=0)
target_link_libraries(vkx_gfx PUBLIC Vulkan::Headers PkgConfig::SDL3 PkgConfig::LIBZSTD)
if(VKX_DLSS_SDK_DIR)
    target_compile_definitions(vkx_gfx PRIVATE HOST_GFX_HAVE_NGX_DLSS=1)
    target_include_directories(vkx_gfx SYSTEM PRIVATE ${VKX_DLSS_SDK_DIR}/include)
    set(VKX_NGX_NOTE ", NGX")
else()
    set(VKX_NGX_NOTE ", NGX stub")
endif()

# ---------------------------------------------------------------- the C ABI and the one archive
add_library(vkx STATIC ${CMAKE_CURRENT_SOURCE_DIR}/abi/vkx_abi.cpp
    $<TARGET_OBJECTS:vkx_os> $<TARGET_OBJECTS:vkx_core> $<TARGET_OBJECTS:vkx_translator> $<TARGET_OBJECTS:vkx_xlat_offline>
    $<TARGET_OBJECTS:vkx_app> $<TARGET_OBJECTS:vkx_hooks>
    $<TARGET_OBJECTS:vkx_gfx_memory> $<TARGET_OBJECTS:vkx_gfx_desc> $<TARGET_OBJECTS:vkx_gfx>)
target_include_directories(vkx PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/abi/include)
target_compile_definitions(vkx PRIVATE VKX_SOURCE_REVISION="${VKX_SOURCE_REVISION}" VKX_NGX_NOTE="${VKX_NGX_NOTE}")
target_link_libraries(vkx PUBLIC Vulkan::Vulkan PkgConfig::SDL3 PkgConfig::LIBZSTD PkgConfig::LIBURING ZLIB::ZLIB
                                 Threads::Threads ${CMAKE_DL_LIBS})
if(VKX_DLSS_SDK_DIR)
    target_link_libraries(vkx PUBLIC ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
endif()
# What a non-CMake host (nativ64-vkx's build.rs) links besides libvkx.a and the system libraries: one
# "search=<dir>" or "static=<name>" per line.
set(VKX_LINK_LINES "")
if(VKX_DLSS_SDK_DIR)
    string(APPEND VKX_LINK_LINES "search=${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64\nstatic=nvsdk_ngx\n")
endif()
file(CONFIGURE OUTPUT ${CMAKE_CURRENT_BINARY_DIR}/vkx_link.txt CONTENT "${VKX_LINK_LINES}")

# A smoke test of the ABI, linked like nativ64 links the archive.
add_executable(vkx_abi_smoke ${CMAKE_CURRENT_SOURCE_DIR}/abi/smoke.c)
target_link_libraries(vkx_abi_smoke PRIVATE vkx)
set_target_properties(vkx_abi_smoke PROPERTIES LINKER_LANGUAGE CXX)

# A driver check, not part of the library: whether vkGetPipelineKeyKHR with a null create info keeps the callee-saved
# registers (NVIDIA 620.85.02 does not: vk_init.cpp). Uses the GPU; run by hand.
add_executable(vkx_pipeline_key_probe ${CMAKE_CURRENT_SOURCE_DIR}/tools/pipeline_key_probe.c
                                      ${CMAKE_CURRENT_SOURCE_DIR}/tools/pipeline_key_probe_call.S)
target_link_libraries(vkx_pipeline_key_probe PRIVATE Vulkan::Vulkan)

# The observation hooks without the title (binder, host functions, two stream handlers through their stubs).
add_executable(vkx_hooks_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/hooks_test.cpp)
target_include_directories(vkx_hooks_test PRIVATE ${H}/app/hooks)
target_link_libraries(vkx_hooks_test PRIVATE vkx)
if(VKX_DLSS_SDK_DIR)
    target_link_libraries(vkx_hooks_test PRIVATE ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
endif()

# Streaming pool sizing and XMem admission at boot, without a device.
add_executable(vkx_boot_pool_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/boot_pool_test.cpp)
target_include_directories(vkx_boot_pool_test PRIVATE ${H})
target_link_libraries(vkx_boot_pool_test PRIVATE vkx)

# SDL backend preference without opening a window.
add_executable(vkx_hdr_wayland_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/hdr_wayland_test.cpp)
target_link_libraries(vkx_hdr_wayland_test PRIVATE vkx)
if(VKX_DLSS_SDK_DIR)
    target_link_libraries(vkx_hdr_wayland_test PRIVATE ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
endif()

# The black-screen run-log diagnostics (present_diag.h): names, skipped-present runs, the picture sample. No device.
add_executable(vkx_present_diag_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/present_diag_test.cpp)
target_include_directories(vkx_present_diag_test PRIVATE ${H})
target_link_libraries(vkx_present_diag_test PRIVATE vkx)
if(VKX_DLSS_SDK_DIR)
    target_link_libraries(vkx_present_diag_test PRIVATE ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
endif()

# PresentX interface failures with test Vulkan entry points, no device.
add_executable(vkx_interface_plane_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/interface_plane_test.cpp)
target_include_directories(vkx_interface_plane_test PRIVATE ${G}/translator/include ${CMAKE_CURRENT_SOURCE_DIR}/shim/app ${H}/app)
target_link_libraries(vkx_interface_plane_test PRIVATE vkx)

# The custom shaders vkx skips stay out of a loaded folder.
add_executable(vkx_custom_shader_skip_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/custom_shader_skip_test.cpp)
target_include_directories(vkx_custom_shader_skip_test PRIVATE ${H})
target_link_libraries(vkx_custom_shader_skip_test PRIVATE vkx)
if(VKX_DLSS_SDK_DIR)
    target_link_libraries(vkx_custom_shader_skip_test PRIVATE ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
endif()

# A8_UNORM render targets (issue #4): drawn, held and read back as the console does, without a device.
add_executable(vkx_a8_render_target_test ${CMAKE_CURRENT_SOURCE_DIR}/tests/a8_render_target_test.cpp)
target_include_directories(vkx_a8_render_target_test PRIVATE ${H})
target_link_libraries(vkx_a8_render_target_test PRIVATE vkx)
if(VKX_DLSS_SDK_DIR)
    target_link_libraries(vkx_a8_render_target_test PRIVATE ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
endif()

# Their handler tests for the groups vkx places (tests/handlers, ported by tools/port_handler_tests.py), against the
# handlers in libvkx.
set(VKX_HT ${CMAKE_CURRENT_SOURCE_DIR}/tests/handlers)
add_executable(vkx_game_events_test ${VKX_HT}/test_game_events.cpp ${VKX_HT}/test_game_events_sink_and_arena.cpp
    ${VKX_HT}/test_game_events_descriptors.cpp ${VKX_HT}/test_game_events_checking.cpp
    ${VKX_HT}/test_game_events_slot2_demand.cpp)
add_executable(vkx_streamed_texture_hooks_test ${VKX_HT}/test_streamed_texture_hooks.cpp)
add_executable(vkx_abi_canary_test ${VKX_HT}/test_abi_canary.cpp ${VKX_HT}/test_abi_canary_trampoline.S)
set(VKX_GRAPHICS_HANDLER_TESTS rt_pool_hooks texture_readback_hooks texture_commit_hooks range_e_publish_gpu_flag
    vehicle_glass_vb_publish boot_pipeline_drain sr_spatial_filter_fullres rt_local_shadows_resolve ultrawide_layout
    video_events)
set(VKX_HANDLER_TESTS vkx_game_events_test vkx_streamed_texture_hooks_test vkx_abi_canary_test)
foreach(n ${VKX_GRAPHICS_HANDLER_TESTS})
    add_executable(vkx_${n}_test ${VKX_HT}/test_${n}.cpp)
    target_compile_definitions(vkx_${n}_test PRIVATE HOST_PATCH_DIR="")
    list(APPEND VKX_HANDLER_TESTS vkx_${n}_test)
endforeach()
foreach(t ${VKX_HANDLER_TESTS})
    target_include_directories(${t} PRIVATE ${VKX_HT} ${H}/app/hooks ${H}/app ${CMAKE_CURRENT_SOURCE_DIR}/shim/app
                                            ${CMAKE_CURRENT_SOURCE_DIR}/shim/platform/storage)
    target_link_libraries(${t} PRIVATE vkx)
    if(VKX_DLSS_SDK_DIR)
        target_link_libraries(${t} PRIVATE ${VKX_DLSS_SDK_DIR}/lib/Linux_x86_64/libnvsdk_ngx.a)
    endif()
endforeach()

# Phase 1's offline census: the title's whole shader corpus through the translator (no device, no title code).
# A developer tool: built only when libblake3 and SPIRV-Tools are installed, so the vkx archive needs neither.
pkg_check_modules(LIBBLAKE3 IMPORTED_TARGET libblake3)
pkg_check_modules(SPIRV_TOOLS IMPORTED_TARGET SPIRV-Tools)
if(LIBBLAKE3_FOUND AND SPIRV_TOOLS_FOUND)
    add_executable(vkx_census ${CMAKE_CURRENT_SOURCE_DIR}/tools/vkx_census.cpp
        $<TARGET_OBJECTS:vkx_translator> $<TARGET_OBJECTS:vkx_xlat_offline>)
    target_include_directories(vkx_census PRIVATE ${G}/translator/include)
    target_link_libraries(vkx_census PRIVATE PkgConfig::LIBBLAKE3 PkgConfig::SPIRV_TOOLS ZLIB::ZLIB Threads::Threads
                                             Vulkan::Headers)
else()
    message(STATUS "vkx_census not built: it needs libblake3 and SPIRV-Tools")
endif()
