/* Synthetic subprocess probe. Stop before entering a PC D3D12 API.
 * Preloaded, it takes the place of every function libvkd3d-proton-d3d12.so and
 * libvkd3d-proton-d3d12core.so export, so a call into either exits 86 with its name. */
#include <unistd.h>

#define TRAP(symbol) \
    __attribute__((ms_abi, noreturn)) void symbol(void) { \
        static const char message[] = "reference call: " #symbol "\n"; \
        (void)write(STDERR_FILENO, message, sizeof(message) - 1); \
        _exit(86); \
    }

TRAP(D3D12CreateDevice)
TRAP(D3D12GetDebugInterface)
TRAP(D3D12SerializeRootSignature)
TRAP(D3D12SerializeVersionedRootSignature)
TRAP(D3D12CreateRootSignatureDeserializer)
TRAP(D3D12CreateVersionedRootSignatureDeserializer)
TRAP(D3D12EnableExperimentalFeatures)
TRAP(D3D12GetInterface)
