// vkx_census: every shader container of the title's package through the translator, offline (no device, no window,
// no title code), the way nativ64's prepare finds them for larp: the SGD5 records (raw deflate) and every DXBC
// container stored as is, in shaders.rpf, the executable and the package DLLs; duplicates by BLAKE3 of the container,
// keyed by its first 16 hex digits like larp's prepare. Each translation is checked by the SPIR-V validator for
// Vulkan 1.4 with scalar block layout.
//
//   vkx_census GAME_DIR OUT.tsv [--profile portable|nvidia] [--jobs N] [--payloads]
//              [--override-list HASHES.tsv] [--no-translate] [--only HASHES.tsv] [--desc-dir DIR] [--dump DIR]
//
// --override-list names the program hashes a shader override pack replaces (tools/override_hashes.py over a pack
// directory given at run time; no pack is part of this tree): each container gets its renderer hash (FNV-1a 64 of the
// container, gfx/desc/pipeline_desc.cpp hash_shader_bytes) and whether the pack replaces it. --no-translate only joins.
// --only translates just the containers whose renderer hash a line of HASHES.tsv starts with (16 hex digits).
// --desc-dir writes each translation's description sidecar there as <renderer hash>.desc (the stock description an
// override's `desc = "stock.desc"` stands for, without the override's own `abi` line).
// --dump writes each container --only names as <renderer hash>.dxbc into DIR (the title's own bytes: a folder
// outside every repository), for device tests that build its pipeline.
//
// The game files are read only (mapped read-only).
#include <algorithm>
#include <cctype>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <map>
#include <mutex>
#include <span>
#include <string>
#include <thread>
#include <unordered_set>
#include <vector>

#include <blake3.h>
#include <fcntl.h>
#include <spirv-tools/libspirv.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <zlib.h>

#include "app/translation_offline.h"

namespace fs = std::filesystem;
namespace xo = vkx::xlat_offline;

namespace {

constexpr uint64_t kMaxFile = 2ull << 30;
constexpr size_t kMaxUnpacked = 64u << 20;

struct Mapped {
    const uint8_t* data = nullptr;
    size_t size = 0;
};

Mapped map_file(const fs::path& p) {
    int fd = ::open(p.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return {};
    struct stat st{};
    ::fstat(fd, &st);
    Mapped m;
    if (st.st_size > 0 && uint64_t(st.st_size) <= kMaxFile) {
        void* at = ::mmap(nullptr, size_t(st.st_size), PROT_READ, MAP_PRIVATE, fd, 0);
        if (at != MAP_FAILED)
            m = {static_cast<const uint8_t*>(at), size_t(st.st_size)};
    }
    ::close(fd);
    return m;
}

uint32_t u32_at(const uint8_t* p) {
    uint32_t v;
    std::memcpy(&v, p, 4);
    return v;
}

struct Item {
    std::string label;
    std::vector<uint8_t> bytes;
};

bool inflate_raw(std::span<const uint8_t> packed, size_t unpacked, std::vector<uint8_t>& out) {
    out.resize(unpacked);
    z_stream z{};
    if (inflateInit2(&z, -15) != Z_OK)
        return false;
    z.next_in = const_cast<Bytef*>(packed.data());
    z.avail_in = uInt(packed.size());
    z.next_out = out.data();
    z.avail_out = uInt(out.size());
    int r = inflate(&z, Z_FINISH);
    const bool ok = r == Z_STREAM_END && z.total_out == unpacked;
    inflateEnd(&z);
    return ok;
}

// The printable name before a record (larp-game sgd5.rs name_before).
std::string name_before(const uint8_t* f, size_t nul) {
    size_t run = nul;
    while (run > 0 && f[run - 1] > 0x20 && f[run - 1] < 0x7f)
        --run;
    for (size_t l = run ? run - 1 : 0; l < nul; ++l)
        if (size_t(f[l]) == nul - l)
            return std::string(reinterpret_cast<const char*>(f + l + 1), nul - l - 1);
    return "?";
}

void find_sources(const fs::path& path, const Mapped& m, std::vector<Item>& out, size_t& bad_records) {
    const uint8_t* f = m.data;
    const size_t n = m.size;
    const std::string file = path.filename().string();
    static const uint8_t kSgd5[4] = {'S', 'G', 'D', '5'};
    static const uint8_t kMarker[4] = {0xe7, 0xdc, 0x0d, 0x00};
    if (std::search(f, f + n, kSgd5, kSgd5 + 4) != f + n) {
        for (const uint8_t* p = f; (p = std::search(p, f + n, kMarker, kMarker + 4)) != f + n; ++p) {
            const size_t at = size_t(p - f);
            if (at < 6 || at + 12 > n)
                continue;
            const uint32_t len = u32_at(f + at - 4);
            const uint32_t unpacked = u32_at(f + at + 8);
            if (u32_at(f + at + 4) != len || len < 12 || unpacked > kMaxUnpacked || at + len > n)
                continue;
            Item it;
            const size_t nul = at - 6;
            char where[32];
            std::snprintf(where, sizeof where, "@%#zx", at);
            it.label = file + where + " " + (f[nul] == 0 ? name_before(f, nul) : "?");
            if (!inflate_raw({f + at + 12, len - 12u}, unpacked, it.bytes)) {
                ++bad_records;
                continue;
            }
            out.push_back(std::move(it));
        }
    }
    static const uint8_t kDxbc[4] = {'D', 'X', 'B', 'C'};
    for (const uint8_t* p = f; (p = std::search(p, f + n, kDxbc, kDxbc + 4)) != f + n; ++p) {
        const size_t at = size_t(p - f);
        if (at + 32 > n)
            continue;
        const uint32_t size = u32_at(f + at + 24);
        const uint32_t parts = u32_at(f + at + 28);
        if (size < 32 || at + size > n || parts == 0 || parts > 64 || 32 + 4ull * parts > size)
            continue;
        bool sane = true;
        for (uint32_t i = 0; i < parts && sane; ++i)
            sane = u32_at(f + at + 32 + 4 * i) + 8 <= size;
        if (!sane)
            continue;
        Item it;
        char where[32];
        std::snprintf(where, sizeof where, "@%#zx", at);
        it.label = file + where;
        it.bytes.assign(f + at, f + at + size);
        out.push_back(std::move(it));
    }
}

std::string hex16(const uint8_t* h) {
    char s[17];
    for (int i = 0; i < 8; ++i)
        std::snprintf(s + 2 * i, 3, "%02x", h[i]);
    return s;
}

std::string clean(std::string s) {
    for (char& c : s)
        if (c == '\t' || c == '\n' || c == '\r')
            c = ' ';
    if (s.size() > 400)
        s.resize(400);
    return s;
}

uint64_t fnv1a(std::span<const uint8_t> b) {
    uint64_t h = 14695981039346656037ull;
    for (uint8_t c : b) {
        h ^= c;
        h *= 1099511628211ull;
    }
    h ^= b.size();
    h *= 1099511628211ull;
    return h;
}

struct Row {
    uint64_t fnv = 0;
    bool overridden = false;
    std::string key, label, stage, result, reason, detail, needs, valid;
    uint32_t payloads = 0, payload = 0, instructions = 0, words = 0;
    double ms = 0;
};

} // namespace

int main(int argc, char** argv) {
    if (argc < 3) {
        std::fprintf(stderr, "usage: vkx_census GAME_DIR OUT.tsv [--profile portable|nvidia] [--jobs N] [--payloads]\n");
        return 2;
    }
    const fs::path game = argv[1];
    const std::string out_path = argv[2];
    const xo::DeviceProfile* profile = &xo::nvidia_profile();
    unsigned jobs = 8;
    bool all_payloads = false;
    bool translate = true;
    std::unordered_set<uint64_t> overrides, only;
    bool have_overrides = false, have_only = false;
    std::string desc_dir, dump_dir;
    auto read_hashes = [](const char* path, std::unordered_set<uint64_t>& into) {
        if (FILE* f = std::fopen(path, "r")) {
            char line[512];
            while (std::fgets(line, sizeof line, f))
                if (std::strlen(line) >= 16 && std::isxdigit(static_cast<unsigned char>(line[0])))
                    into.insert(std::strtoull(std::string(line, 16).c_str(), nullptr, 16));
            std::fclose(f);
        }
    };
    for (int i = 3; i < argc; ++i) {
        std::string a = argv[i];
        if (a == "--profile" && i + 1 < argc)
            profile = std::string(argv[++i]) == "portable" ? &xo::portable_profile() : &xo::nvidia_profile();
        else if (a == "--jobs" && i + 1 < argc)
            jobs = unsigned(std::max(1, std::atoi(argv[++i])));
        else if (a == "--payloads")
            all_payloads = true;
        else if (a == "--no-translate")
            translate = false;
        else if (a == "--only" && i + 1 < argc) {
            have_only = true;
            read_hashes(argv[++i], only);
        } else if (a == "--desc-dir" && i + 1 < argc)
            desc_dir = argv[++i];
        else if (a == "--dump" && i + 1 < argc)
            dump_dir = argv[++i];
        else if (a == "--override-list" && i + 1 < argc) {
            have_overrides = true;
            if (FILE* f = std::fopen(argv[++i], "r")) {
                char line[512];
                while (std::fgets(line, sizeof line, f))
                    if (std::strlen(line) > 16 && line[16] == '\t')
                        overrides.insert(std::strtoull(std::string(line, 16).c_str(), nullptr, 16));
                std::fclose(f);
            }
        }
    }

    // The files larp's prepare finds shaders in: shaders.rpf, the executable and the package DLLs.
    std::vector<fs::path> files;
    for (const auto& e : fs::directory_iterator(game)) {
        if (!e.is_regular_file())
            continue;
        std::string name = e.path().filename().string();
        std::string lower = name;
        std::transform(lower.begin(), lower.end(), lower.begin(), ::tolower);
        if (lower == "shaders.rpf" || lower.ends_with(".exe") || lower.ends_with(".dll"))
            files.push_back(e.path());
    }
    std::sort(files.begin(), files.end());

    const auto t0 = std::chrono::steady_clock::now();
    std::vector<Item> found;
    size_t bad_records = 0;
    for (const fs::path& p : files) {
        Mapped m = map_file(p);
        if (!m.data)
            continue;
        const size_t before = found.size();
        find_sources(p, m, found, bad_records);
        std::fprintf(stderr, "census: %s: %zu containers\n", p.filename().c_str(), found.size() - before);
        ::munmap(const_cast<uint8_t*>(m.data), m.size);
    }
    // Duplicates by BLAKE3 of the container, as larp's prepare.
    std::vector<std::pair<std::string, Item*>> unique;
    std::unordered_set<std::string> seen;
    for (Item& it : found) {
        uint8_t h[32];
        blake3_hasher b;
        blake3_hasher_init(&b);
        blake3_hasher_update(&b, it.bytes.data(), it.bytes.size());
        blake3_hasher_finalize(&b, h, 32);
        std::string full(reinterpret_cast<char*>(h), 32);
        if (seen.insert(full).second)
            unique.emplace_back(hex16(h), &it);
    }
    const auto t1 = std::chrono::steady_clock::now();
    std::fprintf(stderr, "census: %zu found, %zu unique, %zu bad records, %.1f s reading; profile %s, %u jobs\n",
                 found.size(), unique.size(), bad_records, std::chrono::duration<double>(t1 - t0).count(),
                 profile->name, jobs);

    std::vector<Row> rows(unique.size());
    std::atomic<size_t> next{0}, done{0};
    auto work = [&] {
        spv_context ctx = spvContextCreate(SPV_ENV_VULKAN_1_4);
        spv_validator_options vo = spvValidatorOptionsCreate();
        spvValidatorOptionsSetScalarBlockLayout(vo, true);
        for (size_t i; (i = next.fetch_add(1)) < unique.size();) {
            const auto& [key, item] = unique[i];
            Row& r = rows[i];
            r.key = key;
            r.label = item->label;
            const std::span<const uint8_t> c(item->bytes);
            r.payloads = xo::payload_count(c);
            r.fnv = fnv1a(c);
            r.overridden = overrides.contains(r.fnv);
            if (!dump_dir.empty() && have_only && only.contains(r.fnv)) {
                char name[32];
                std::snprintf(name, sizeof name, "%016llx.dxbc", static_cast<unsigned long long>(r.fnv));
                if (FILE* f = std::fopen((fs::path(dump_dir) / name).c_str(), "wb")) {
                    std::fwrite(c.data(), 1, c.size(), f);
                    std::fclose(f);
                }
            }
            if (!translate || (have_only && !only.contains(r.fnv))) {
                r.result = "-";
                done.fetch_add(1);
                continue;
            }
            uint64_t h = 0;
            for (int k = 0; k < 16; k += 2)
                h = h << 8 | std::stoul(key.substr(k, 2), nullptr, 16);
            const auto a = std::chrono::steady_clock::now();
            xo::Result t = xo::translate(c, h, 0, *profile);
            r.ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - a).count();
            r.payload = t.payload;
            r.instructions = t.instructions;
            r.stage = xo::stage_name(t.stage);
            r.needs = t.needs;
            if (!t.translated) {
                r.result = "refused";
                r.reason = t.reason;
                r.detail = clean(t.detail);
            } else {
                r.result = "translated";
                r.words = uint32_t(t.spirv.size());
                if (!desc_dir.empty()) {
                    char name[32];
                    std::snprintf(name, sizeof name, "%016llx.desc", static_cast<unsigned long long>(r.fnv));
                    if (FILE* f = std::fopen((fs::path(desc_dir) / name).c_str(), "w")) {
                        std::fwrite(t.desc.data(), 1, t.desc.size(), f);
                        std::fclose(f);
                    }
                }
                spv_const_binary_t bin{t.spirv.data(), t.spirv.size()};
                spv_diagnostic diag = nullptr;
                const spv_result_t v = spvValidateWithOptions(ctx, vo, &bin, &diag);
                if (v == SPV_SUCCESS) {
                    r.valid = "valid";
                } else {
                    r.valid = "invalid";
                    r.detail = clean(diag && diag->error ? diag->error : "validator failed");
                }
                spvDiagnosticDestroy(diag);
            }
            // Payload 1 of a two-payload container (the plain vertex form), when asked: counted in its own fields.
            if (all_payloads && r.payloads > 1) {
                xo::Result p1 = xo::translate(c, h, 1, *profile);
                if (!p1.translated)
                    r.reason += (r.reason.empty() ? "" : ",") + std::string("p1:") + p1.reason;
            }
            const size_t d = done.fetch_add(1) + 1;
            if (d % 2000 == 0)
                std::fprintf(stderr, "census: %zu/%zu\n", d, unique.size());
        }
        spvValidatorOptionsDestroy(vo);
        spvContextDestroy(ctx);
    };
    std::vector<std::thread> pool;
    for (unsigned j = 0; j < jobs; ++j)
        pool.emplace_back(work);
    for (auto& t : pool)
        t.join();
    const auto t2 = std::chrono::steady_clock::now();

    FILE* out = std::fopen(out_path.c_str(), "w");
    if (!out)
        return 1;
    std::fprintf(out, "key\tfnv\toverride\tlabel\tpayloads\tpayload\tstage\tresult\treason\tvalid\tinstructions\twords\tms\tneeds\tdetail\n");
    std::map<std::string, size_t> by_result, by_stage, by_reason;
    size_t valid = 0, invalid = 0;
    for (const Row& r : rows) {
        std::fprintf(out, "%s\t%016llx\t%s\t%s\t%u\t%u\t%s\t%s\t%s\t%s\t%u\t%u\t%.2f\t%s\t%s\n", r.key.c_str(),
                     (unsigned long long)r.fnv, r.overridden ? "yes" : "no", clean(r.label).c_str(), r.payloads, r.payload, r.stage.c_str(), r.result.c_str(),
                     r.reason.c_str(), r.valid.c_str(), r.instructions, r.words, r.ms, r.needs.c_str(),
                     r.detail.c_str());
        ++by_result[r.result];
        if (r.result == "translated")
            ++by_stage[r.stage];
        else
            ++by_reason[r.reason];
        valid += r.valid == "valid";
        invalid += r.valid == "invalid";
    }
    std::fclose(out);
    std::printf("census: profile=%s found=%zu unique=%zu bad_records=%zu translated=%zu refused=%zu valid=%zu "
                "invalid=%zu seconds_read=%.1f seconds_translate=%.1f\n",
                profile->name, found.size(), unique.size(), bad_records, by_result["translated"],
                by_result["refused"], valid, invalid, std::chrono::duration<double>(t1 - t0).count(),
                std::chrono::duration<double>(t2 - t1).count());
    if (have_overrides) {
        size_t covered = 0, covered_refused = 0, covered_translated = 0;
        std::unordered_set<uint64_t> in_corpus;
        for (const Row& r : rows) {
            in_corpus.insert(r.fnv);
            if (r.overridden) {
                ++covered;
                covered_refused += r.result == "refused";
                covered_translated += r.result == "translated";
            }
        }
        size_t unmatched = 0;
        for (uint64_t h : overrides)
            unmatched += !in_corpus.contains(h);
        std::printf("census: overrides listed=%zu in_corpus=%zu not_in_corpus=%zu corpus_covered=%zu "
                    "covering_refused=%zu covering_translated=%zu\n",
                    overrides.size(), overrides.size() - unmatched, unmatched, covered, covered_refused,
                    covered_translated);
    }
    for (const auto& [s, n] : by_stage)
        std::printf("census: translated stage %s %zu\n", s.c_str(), n);
    for (const auto& [s, n] : by_reason)
        std::printf("census: refused %s %zu\n", s.c_str(), n);
    return 0;
}
