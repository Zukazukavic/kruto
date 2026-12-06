// larp, Linux: the one interface id D3D12 Memory Allocator names that no
// library defines (vkd3d-proton's headers only declare it; Windows has it
// in its import libraries). Weak, in case the program links another.
#include <vkd3d_windows.h>

extern "C" __attribute__((weak)) const GUID IID_IUnknown = {0x00000000, 0x0000, 0x0000, {0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46}};
