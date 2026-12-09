// Execute the shader's scalar pack on known FP16 values without a device.
#include <algorithm>
#include <bit>
#include <cstdint>
using uint = uint32_t;
using std::max;
using std::min;
static uint asuint(float f) { return std::bit_cast<uint>(f); }
static float asfloat(uint u) { return std::bit_cast<float>(u); }
#include "pack.hlsl"
extern "C" uint larp_test_pack_rgb9e5(float r, float g, float b) { return pack_rgb9e5(r,g,b); }
