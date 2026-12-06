// larp, Linux: force-included before D3D12 Memory Allocator v3.3.0
// (unmodified but for one #ifdef'd line in D3D12MemAlloc.cpp) and shim.cpp,
// so that they compile against native vkd3d-proton's installed headers
// (`<prefix>/include/vkd3d-proton`), not DirectX-Headers: vkd3d-proton's
// methods that return a struct take a result pointer after `this`, and its
// WCHAR is 16 bits, as our DXGI's. From larp-port-2026-12-06/STAGE0.md,
// section 3. Build with -std=gnu++17 (vkd3d's __uuidof uses GNU typeof).
//
// WIDL_EXPLICIT_AGGREGATE_RETURNS: with it the C++ classes declare the
// struct-returning methods (GetResourceAllocationInfo and others) as
// vkd3d-proton implements them.
#define WIDL_EXPLICIT_AGGREGATE_RETURNS
#define NOMINMAX
#include <cstddef>
#include <cstdlib>
#include <cstring>
#include <climits>
#include <cwchar>
// vkd3d's WCHAR is unsigned short (what its SetName reads). D3D12MA's own
// wide strings (names it keeps, the JSON it builds) are L"" literals and
// wcslen, so for D3D12MA's sources WCHAR/LPCWSTR are wchar_t; vkd3d's
// headers keep 16 bits under other names, so a wide string passed across
// to D3D12 is a compile error.
#define WCHAR vkd3d_WCHAR
#define LPCWSTR vkd3d_LPCWSTR
#include <vkd3d_windows.h>
#include <vkd3d_d3d12.h>
#include <vkd3d_dxgi1_4.h>
#undef WCHAR
#undef LPCWSTR
typedef wchar_t WCHAR;
typedef const wchar_t *LPCWSTR;
#define ZeroMemory(p, n) memset((p), 0, (n))
inline bool operator==(const GUID &a, const GUID &b) { return !memcmp(&a, &b, sizeof(GUID)); }
#define D3D12MA_D3D12_HEADERS_ALREADY_INCLUDED
// For shim.cpp (one use).
#define IID_PPV_ARGS(pp) __uuidof(**(pp)), reinterpret_cast<void **>(pp)
