#pragma once

#include <cstdint>
#include <cstring>

namespace host::gfx::xlat_detail {

struct ChangedPushRange {
    uint32_t begin, end;
};

// Only the first comparable bytes have a known prior value. An unknown suffix must be written.
// Return offsets relative to the caller's span, not the entire push block.
inline ChangedPushRange changed_push_range(const uint8_t* data, const uint8_t* prior, uint32_t bytes,
                                           uint32_t comparable) {
    uint32_t begin = 0, end = bytes;
    while (begin + 8u <= comparable && std::memcmp(data + begin, prior + begin, 8) == 0)
        begin += 8u;
    if (begin + 4u <= comparable && std::memcmp(data + begin, prior + begin, 4) == 0)
        begin += 4u;
    if (end == comparable) {
        while (end >= begin + 8u && std::memcmp(data + end - 8u, prior + end - 8u, 8) == 0)
            end -= 8u;
        if (end >= begin + 4u && std::memcmp(data + end - 4u, prior + end - 4u, 4) == 0)
            end -= 4u;
    }
    return {begin, end};
}

} // namespace host::gfx::xlat_detail
