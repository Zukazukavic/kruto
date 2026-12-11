// The C ABI: version, build info and the host callbacks.
#include "vkx.h"
#include "vkx_host.h"

#include <atomic>
#include <cstddef>
#include <cstring>

namespace {
std::atomic<const VkxHostCallbacks*> g_host{nullptr};
VkxHostCallbacks g_host_copy{};
// The 0.1 layout: struct_size, set_last_error, log_line.
constexpr size_t kHostV01 = offsetof(VkxHostCallbacks, adopt_thread);
} // namespace

namespace vkx {
const VkxHostCallbacks* host() {
    return g_host.load(std::memory_order_acquire);
}
} // namespace vkx

namespace host::win32 {
void set_last_error(uint32_t code) {
    const VkxHostCallbacks* h = vkx::host();
    if (h && h->set_last_error)
        h->set_last_error(code);
}
} // namespace host::win32

extern "C" uint32_t vkx_abi_version(void) {
    return (uint32_t{VKX_ABI_MAJOR} << 16) | VKX_ABI_MINOR;
}

extern "C" const char* vkx_build_info(void) {
    return "vkx-native " VKX_SOURCE_REVISION " (no built-in shader overrides" VKX_NGX_NOTE ")";
}

extern "C" int32_t vkx_init(const VkxHostCallbacks* host) {
    if (!host || host->struct_size < kHostV01 || !host->set_last_error)
        return -1;
    VkxHostCallbacks copy{};
    std::memcpy(&copy, host, host->struct_size < sizeof copy ? host->struct_size : sizeof copy);
    copy.struct_size = sizeof copy;
    g_host_copy = copy;
    g_host.store(&g_host_copy, std::memory_order_release);
    return 0;
}

extern "C" void vkx_shutdown(void) {
    g_host.store(nullptr, std::memory_order_release);
}
