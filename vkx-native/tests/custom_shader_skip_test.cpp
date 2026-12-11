// The custom shaders vkx skips (shader_overrides.cpp kSkippedCustomShaders) stay out of a loaded folder; the rest load.
#include "gfx/shader_overrides.h"

#include <cstdint>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <string>
#include <unistd.h>

namespace {

void write_spirv(const std::filesystem::path& p) {
    const uint32_t words[5] = {0x07230203u, 0x00010000u, 0u, 1u, 0u};
    std::ofstream(p, std::ios::binary).write(reinterpret_cast<const char*>(words), sizeof words);
}

int failures = 0;

void check(bool ok, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "FAIL: %s\n", what);
        ++failures;
    }
}

} // namespace

int main() {
    namespace fs = std::filesystem;
    const fs::path dir = fs::temp_directory_path() / ("vkx-skip-test-" + std::to_string(::getpid()));
    fs::create_directories(dir);
    write_spirv(dir / "0123456789abcdef.spv");
    write_spirv(dir / "ed8597baadeba26c.spv");
    write_spirv(dir / "5eb35d75c2e99103.spv");
    const auto all = host::gfx::load_shader_overrides(dir.string());
    const auto& st = all.stages;
    check(st.count(0x0123456789abcdefull) == 1 && !st.at(0x0123456789abcdefull).builtin, "an ordinary custom shader loads");
    check(st.count(0xed8597baadeba26cull) == 0, "the glass pixel shader is skipped");
    check(st.count(0x5eb35d75c2e99103ull) == 0, "the glass vertex shader is skipped");
    fs::remove(dir / "0123456789abcdef.spv");
    const auto only_glass = host::gfx::load_shader_overrides(dir.string());
    check(only_glass.external_digest == 0, "a folder of skipped shaders only has no external digest");
    check(all.external_digest != 0, "the ordinary one counts in the digest");
    fs::remove_all(dir);
    if (failures)
        return 1;
    std::puts("custom_shader_skip_test: ok");
    return 0;
}
