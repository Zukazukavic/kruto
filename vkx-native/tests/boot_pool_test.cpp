// Exercise the real XMem budget check. Linux backs these frame IDs only on first touch.
#include "gfx/memory/game_budgets.h"
#include "mem/xmem.h"
#include "vkx.h"

#include <cstdio>
#include <cstdlib>
#include <vector>

namespace {
using namespace host::gfx::memory;
constexpr uint64_t MiB = 1ull << 20;
constexpr uint64_t GiB = 1ull << 30;
constexpr uint64_t page = host::mem::kPageSize;

void check(bool ok, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "boot_pool_test: %s failed\n", what);
        std::exit(1);
    }
}

void set_last_error(uint32_t) {}

void reported_allocation() {
    // Issue #9: 16 GiB installed, less than 16 GiB visible to Linux. Use a representative
    // MemTotal that yields the logged title budget, not the test machine's RAM.
    VkxHostCallbacks host_callbacks{sizeof host_callbacks, set_last_error};
    check(vkx_init(&host_callbacks) == 0, "init");
    VkxMemConfig config{sizeof config, "11796", 0};
    check(vkx_mem_start(&config) == 0, "start XMem");
    VkxMemStats stats{sizeof stats};
    check(vkx_mem_stats(&stats) == 0 && stats.title_budget_bytes == host::mem::derive_title_budget_bytes(15892 * MiB),
          "auto title budget");
    using Alloc = int32_t(__attribute__((ms_abi)) *)(uint64_t, uint64_t*, uint64_t*);
    using Free = int32_t(__attribute__((ms_abi)) *)(uint64_t, const uint64_t*);
    auto alloc = reinterpret_cast<Alloc>(vkx_lookup_export("xmem.dll", "XMemAllocatePhysicalPages"));
    auto release = reinterpret_cast<Free>(vkx_lookup_export("xmem.dll", "XMemFreePhysicalPages"));
    check(alloc && release, "XMem exports");
    uint64_t used = 6471 * MiB / page;
    std::vector<uint64_t> prior(used);
    check(alloc(0x180, &used, prior.data()) && used == prior.size(), "prior allocations");
    const auto b = boot_budgets_for_card(16303 * MiB, 0, stats.title_budget_bytes).budgets;
    uint64_t count = b.page_pool / page;
    std::vector<uint64_t> pool(count);
    check(alloc(0x180, &count, pool.data()) && count == pool.size(), "admit entire streaming pool");
    check(b.page_pool == 4628 * MiB && b.main > kSeriesSBudgets.main && b.main < kSeriesXBudgets.main,
          "scale streaming categories with the pool");
    check(vkx_mem_stats(&stats) == 0 && stats.title_budget_bytes - stats.title_used_bytes == 697 * MiB,
          "remaining XMem budget");
    check(release(count, pool.data()) && release(used, prior.data()), "release frames");
    vkx_shutdown();
}

void tiers() {
    constexpr uint64_t tight = 11796 * MiB;
    constexpr uint64_t stock = host::mem::kSeriesXTitleBytes;
    const auto pool = [](uint64_t vram, uint64_t title) {
        return boot_budgets_for_card(vram, 0, title).budgets.page_pool;
    };
    check(pool(10 * GiB - 1, tight) == kSeriesSBudgets.page_pool, "small card floor");
    check(pool(10 * GiB, tight + page - 1) == 4628 * MiB, "10 GiB boundary and page alignment");
    check(pool(16 * GiB, 11 * GiB) == kSeriesSBudgets.page_pool, "low title budget floor");
    check(pool(16 * GiB, stock) == kSeriesXBudgets.page_pool, "stock title budget");
    check(pool(20 * GiB, tight) == 4628 * MiB, "large card with low RAM");
    check(pool(32 * GiB, 24 * GiB) == 10 * GiB, "large card with ample RAM");
    check(boot_budgets_for_card(0, 16 * GiB, tight).budgets.page_pool == 4628 * MiB, "unknown VRAM");
    const auto fallback = static_budgets_for_card(16 * GiB, 0, tight);
    check(fallback.budgets.page_pool == 4628 * MiB && fallback.budgets.main == kSeriesSBudgets.main,
          "static fallback caps the pool but keeps static categories");
    check(static_budgets_for_card(16 * GiB, 0, stock).budgets.page_pool == kSeriesXBudgets.page_pool,
          "static stock budget");
    check(static_budgets_for_card(8 * GiB, 0, tight).budgets.page_pool == kSeriesSBudgets.page_pool,
          "static small card floor");
}
} // namespace

int main() {
    reported_allocation();
    tiers();
    std::puts("boot_pool_test: ok");
}
