// Native Windows CPU + RAM + NVMe (CreateFileMapping / MapViewOfFile) 0-Token Hunter
// Safely utilizes up to 50% of available Windows RAM + fast NVMe file-backed mmap
// (auto-sized from GlobalMemoryStatusEx -> NEVER causes OOM on 16 GiB / 32 GiB / 64 GiB PCs!).
//
// Phase 1: Parallel segmented NVMe-mmapped odd-only prime bitset (8 GiB -> primes up to 137.4 BILLION!)
//          Sweeps oeis-a077028 (33 pts) & oeis-a155904 (36 pts) in disjoint Windows ranges (100B+!).
// Phase 2: Continuous-epoch RAM Meet-in-the-Middle hash table (auto-sized 4 / 8 / 16 GiB)
//          hunting Euler's sextic sum-of-powers (74 pts) at disjoint start_f = 20000!
//
// Compile (MinGW-w64 g++):
//   g++ -O3 -std=c++17 -pthread hunter_win_ram_nvme.cpp -o hunter_win_ram_nvme.exe
// Compile (MSVC):
//   cl /O2 /EHsc /std:c++17 hunter_win_ram_nvme.cpp /Fe:hunter_win_ram_nvme.exe

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <algorithm>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <string>
#include <thread>
#include <vector>

using u64 = uint64_t;
using u32 = uint32_t;

// Portable 128-bit unsigned integer (compiles on BOTH MSVC and MinGW/Clang!)
struct u128_t {
    u64 lo, hi;
    bool operator==(const u128_t &o) const { return lo == o.lo && hi == o.hi; }
    bool operator>(const u128_t &o) const { return hi > o.hi || (hi == o.hi && lo > o.lo); }
    bool operator<(const u128_t &o) const { return hi < o.hi || (hi == o.hi && lo < o.lo); }
    bool operator>=(const u128_t &o) const { return !(*this < o); }
    bool operator<=(const u128_t &o) const { return !(*this > o); }
};

static inline u128_t add128(u128_t a, u128_t b) {
    u64 lo = a.lo + b.lo;
    return { lo, a.hi + b.hi + (lo < a.lo ? 1ULL : 0ULL) };
}

static inline u128_t sub128(u128_t a, u128_t b) {
    return { a.lo - b.lo, a.hi - b.hi - (a.lo < b.lo ? 1ULL : 0ULL) };
}

static inline u128_t mul64_128(u64 a, u64 b) {
    u64 a0 = (u32)a, a1 = a >> 32;
    u64 b0 = (u32)b, b1 = b >> 32;
    u64 p00 = a0 * b0;
    u64 p01 = a0 * b1;
    u64 p10 = a1 * b0;
    u64 p11 = a1 * b1;
    u64 mid = (p00 >> 32) + (u32)p01 + (u32)p10;
    u64 lo = (u32)p00 | (mid << 32);
    u64 hi = p11 + (p01 >> 32) + (p10 >> 32) + (mid >> 32);
    return { lo, hi };
}

static inline u128_t mul128_lo(u128_t a, u128_t b) {
    u128_t p = mul64_128(a.lo, b.lo);
    p.hi += a.lo * b.hi + a.hi * b.lo;
    return p;
}

static inline u128_t pow6_128(u64 x) {
    u128_t v{ x, 0 };
    u128_t v2 = mul128_lo(v, v);
    u128_t v4 = mul128_lo(v2, v2);
    return mul128_lo(v4, v2);
}

static inline u64 mix64(u128_t v) {
    u64 h = v.lo ^ (v.hi * 0x9e3779b97f4a7c15ULL);
    h ^= h >> 30;
    h *= 0xbf58476d1ce4e5b9ULL;
    h ^= h >> 27;
    h *= 0x94d049bb133111ebULL;
    return h ^ (h >> 31);
}

static inline void log_hit(const char *pid, int pts, const char *detail) {
    std::printf("HIT_CONFIRMED | ts=%ld | id=%s | pts=%d | %s\n",
                (long)std::time(nullptr), pid, pts, detail);
    std::fflush(stdout);
}

int main(int argc, char **argv) {
    SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);

    unsigned hw = std::thread::hardware_concurrency();
    int nthreads = hw > 2 ? (int)(hw - 2) : 1; // Always leave 2 threads for OS + GPU driver!
    u64 start_f = 20000;
    std::string nvme_file = "win_primes_8G.bin";
    if (argc >= 2) nthreads = std::max(1, std::atoi(argv[1]));
    if (argc >= 3) start_f = _strtoui64(argv[2], nullptr, 10);
    if (argc >= 4) nvme_file = argv[3];

    // Auto-size MITM table safely to <= 45% of available physical RAM (zero OOM risk!)
    MEMORYSTATUSEX ms{};
    ms.dwLength = sizeof(ms);
    GlobalMemoryStatusEx(&ms);
    u64 avail_gib = ms.ullAvailPhys / (1ULL << 30);
    u64 mitm_gib = 4;
    if (avail_gib >= 40) mitm_gib = 16;
    else if (avail_gib >= 20) mitm_gib = 8;
    else if (avail_gib >= 10) mitm_gib = 4;
    else mitm_gib = 2;

    const u64 MITM_SLOTS = (mitm_gib * (1ULL << 30)) / sizeof(u64);
    const u64 MITM_MASK = MITM_SLOTS - 1ULL;
    const u64 SIEVE_BYTES = 8ULL * (1ULL << 30); // 8 GiB NVMe-mmapped odd-only prime bitset -> 137.4B!
    const u64 SIEVE_MAX = SIEVE_BYTES * 16ULL - 1ULL;

    std::printf("WIN_RAM_NVME_START | threads=%d | avail_ram_GiB=%llu | mitm_GiB=%llu | nvme_sieve_GiB=8.0 | start_f=%llu | ts=%ld\n",
                nthreads, (unsigned long long)avail_gib, (unsigned long long)mitm_gib,
                (unsigned long long)start_f, (long)std::time(nullptr));
    std::fflush(stdout);

    // 1. NVMe-backed 8 GiB Prime Bitset via Windows CreateFileMappingA (primes up to 137.4 BILLION!)
    HANDLE hFile = CreateFileA(nvme_file.c_str(), GENERIC_READ | GENERIC_WRITE,
                               FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS,
                               FILE_ATTRIBUTE_NORMAL, nullptr);
    if (hFile != INVALID_HANDLE_VALUE) {
        LARGE_INTEGER sz{};
        sz.QuadPart = (LONGLONG)SIEVE_BYTES;
        SetFilePointerEx(hFile, sz, nullptr, FILE_BEGIN);
        SetEndOfFile(hFile);
        HANDLE hMap = CreateFileMappingA(hFile, nullptr, PAGE_READWRITE, sz.HighPart, sz.LowPart, nullptr);
        if (hMap) {
            uint8_t *is_comp = (uint8_t *)MapViewOfFile(hMap, FILE_MAP_ALL_ACCESS, 0, 0, (SIZE_T)SIEVE_BYTES);
            if (is_comp) {
                std::string ready_file = nvme_file + ".ready";
                if (GetFileAttributesA(ready_file.c_str()) == INVALID_FILE_ATTRIBUTES) {
                    const u64 SMALL_LIM = 371000;
                    std::vector<uint8_t> sc(SMALL_LIM + 1, 0);
                    std::vector<u32> bp;
                    for (u64 i = 3; i <= SMALL_LIM; i += 2) {
                        if (!sc[i]) {
                            bp.push_back((u32)i);
                            for (u64 j = i * i; j <= SMALL_LIM; j += 2 * i) sc[j] = 1;
                        }
                    }
                    const u64 SEG = 1ULL << 20;
                    const u64 NSEGS = SIEVE_BYTES / SEG;
                    std::atomic<u64> next_seg{0};
                    auto sw = [&]() {
                        std::vector<uint8_t> buf(SEG);
                        while (true) {
                            u64 seg = next_seg.fetch_add(1, std::memory_order_relaxed);
                            if (seg >= NSEGS) break;
                            std::memset(buf.data(), 0, SEG);
                            if (seg == 0) buf[0] |= 1;
                            u64 blo = seg * SEG * 8ULL, bhi = blo + SEG * 8ULL;
                            u64 nlo = 2ULL * blo + 1ULL, nhi = 2ULL * bhi - 1ULL;
                            for (u32 p : bp) {
                                u64 pp = (u64)p * (u64)p;
                                if (pp > nhi) break;
                                u64 st = pp;
                                if (st < nlo) {
                                    u64 rem = nlo % p;
                                    st = rem ? (nlo + (p - rem)) : nlo;
                                    if ((st & 1ULL) == 0) st += p;
                                }
                                for (u64 x = st; x <= nhi; x += 2ULL * p) {
                                    u64 b = (x >> 1) - blo;
                                    buf[b >> 3] |= (uint8_t)(1u << (b & 7u));
                                }
                            }
                            std::memcpy(is_comp + seg * SEG, buf.data(), SEG);
                            if ((seg % 1024) == 0) {
                                std::printf("WIN_NVME_SIEVE | %.1f / 8.0 GiB | ts=%ld\n",
                                            (double)seg / 1024.0, (long)std::time(nullptr));
                                std::fflush(stdout);
                            }
                        }
                    };
                    std::vector<std::thread> ts;
                    for (int i = 0; i < nthreads; ++i) ts.emplace_back(sw);
                    for (auto &t : ts) t.join();
                    HANDLE hr = CreateFileA(ready_file.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
                    if (hr != INVALID_HANDLE_VALUE) CloseHandle(hr);
                }
                auto is_prime_o1 = [&](u64 n) -> bool {
                    if (n < 2) return false;
                    if (n == 2) return true;
                    if ((n & 1ULL) == 0) return false;
                    u64 b = n >> 1;
                    return ((is_comp[b >> 3] >> (b & 7u)) & 1u) == 0;
                };
                // Disjoint sweep of oeis-a077028 (33 pts) from 100M -> 137.4B!
                const u64 CHUNK = 20000000ULL;
                std::atomic<u64> nc{0};
                auto w077 = [&]() {
                    while (true) {
                        u64 c = nc.fetch_add(1, std::memory_order_relaxed);
                        u64 lo = 100000001ULL + c * CHUNK;
                        if ((lo & 1ULL) == 0) lo++;
                        if (lo >= SIEVE_MAX) break;
                        u64 hi = std::min(SIEVE_MAX, lo + CHUNK);
                        for (u64 n = lo; n < hi; n += 2) {
                            if (is_prime_o1(n)) continue;
                            bool ok = false;
                            for (u64 k = 1; ; ++k) {
                                u64 t = 2ULL * k * k;
                                if (t >= n) break;
                                if (is_prime_o1(n - t)) { ok = true; break; }
                            }
                            if (!ok) {
                                char buf[64];
                                std::snprintf(buf, sizeof(buf), "n=%llu", (unsigned long long)n);
                                log_hit("oeis-a077028", 33, buf);
                            }
                        }
                        if ((c % 250) == 0) {
                            std::printf("WIN_NVME_A077028 | verified<=%llu / %llu | ts=%ld\n",
                                        (unsigned long long)hi, (unsigned long long)SIEVE_MAX, (long)std::time(nullptr));
                            std::fflush(stdout);
                        }
                    }
                };
                std::vector<std::thread> ts;
                for (int i = 0; i < nthreads; ++i) ts.emplace_back(w077);
                for (auto &t : ts) t.join();
                UnmapViewOfFile(is_comp);
            }
            CloseHandle(hMap);
        }
        CloseHandle(hFile);
    }

    // 2. Continuous-epoch RAM MITM Euler Sextic Hunter (74 liquid pts, disjoint start_f=20000!)
    std::vector<std::atomic<u64>> table(MITM_SLOTS);
    for (u64 i = 0; i < MITM_SLOTS; ++i) table[i].store(0ULL, std::memory_order_relaxed);
    std::printf("WIN_MITM_ALLOCATED | GiB=%llu | ts=%ld\n", (unsigned long long)mitm_gib, (long)std::time(nullptr));
    std::fflush(stdout);

    const u32 MAX_X = 40000;
    std::vector<u128_t> p6(MAX_X + 1, {0, 0});
    for (u32 i = 1; i <= MAX_X; ++i) p6[i] = pow6_128(i);

    const u32 WIN = (mitm_gib >= 8) ? 1023 : 600;
    for (u32 epoch = 0; ; ++epoch) {
        u32 base = epoch * WIN;
        if (base + WIN > MAX_X) { epoch = 0; base = 0; }
        if (epoch > 0) {
            for (u64 i = 0; i < MITM_SLOTS; ++i) table[i].store(0ULL, std::memory_order_relaxed);
        }
        std::atomic<u32> na{1};
        auto fw = [&]() {
            while (true) {
                u32 da = na.fetch_add(1, std::memory_order_relaxed);
                if (da > WIN) break;
                u128_t pa = p6[base + da];
                for (u32 db = da; db <= WIN; ++db) {
                    u128_t pab = add128(pa, p6[base + db]);
                    for (u32 dc = db; dc <= WIN; ++dc) {
                        u128_t s = add128(pab, p6[base + dc]);
                        u64 h = mix64(s);
                        u64 tag = (h >> 30) | 1ULL;
                        u64 entry = (tag << 30) | ((u64)da << 20) | ((u64)db << 10) | (u64)dc;
                        u64 idx = h & MITM_MASK;
                        u64 exp = 0ULL;
                        while (!table[idx].compare_exchange_weak(exp, entry, std::memory_order_relaxed)) {
                            idx = (idx + 1ULL) & MITM_MASK;
                            exp = 0ULL;
                        }
                    }
                }
            }
        };
        {
            std::vector<std::thread> ts;
            for (int i = 0; i < nthreads; ++i) ts.emplace_back(fw);
            for (auto &t : ts) t.join();
        }
        std::printf("WIN_MITM_BUILT | epoch=%u | abc=[%u..%u] | ts=%ld\n",
                    epoch, base + 1, base + WIN, (long)std::time(nullptr));
        std::fflush(stdout);

        u32 sf = (u32)std::max<u64>(start_f, (u64)(base + 2));
        std::atomic<u32> nf{sf};
        auto qw = [&]() {
            while (true) {
                u32 f = nf.fetch_add(1, std::memory_order_relaxed);
                if (f > MAX_X) break;
                u128_t pf = p6[f];
                u128_t pmax = p6[base + WIN];
                u128_t max_lhs = add128(add128(pmax, pmax), pmax);
                u128_t pmin = p6[base + 1];
                u128_t min_lhs = add128(add128(pmin, pmin), pmin);
                for (u32 d = 1; d < f; ++d) {
                    u128_t rem1 = sub128(pf, p6[d]);
                    if (rem1 <= min_lhs) break;
                    for (u32 e = d; e < f; ++e) {
                        if (p6[e] >= rem1) break;
                        u128_t target = sub128(rem1, p6[e]);
                        if (target > max_lhs) continue;
                        if (target < min_lhs) break;
                        u64 h = mix64(target);
                        u64 tag = (h >> 30) | 1ULL;
                        u64 idx = h & MITM_MASK;
                        while (true) {
                            u64 slot = table[idx].load(std::memory_order_relaxed);
                            if (slot == 0ULL) break;
                            if ((slot >> 30) == tag) {
                                u32 a = base + (u32)((slot >> 20) & 1023u);
                                u32 b = base + (u32)((slot >> 10) & 1023u);
                                u32 c = base + (u32)(slot & 1023u);
                                if (add128(add128(p6[a], p6[b]), p6[c]) == target) {
                                    char buf[160];
                                    std::snprintf(buf, sizeof(buf), "a=%u b=%u c=%u d=%u e=%u f=%u", a, b, c, d, e, f);
                                    log_hit("opg-a-sextic-counterexample-to-eulers-sum-of-powers-conjecture", 74, buf);
                                }
                            }
                            idx = (idx + 1ULL) & MITM_MASK;
                        }
                    }
                }
                if ((f % 200) == 0) {
                    std::printf("WIN_MITM_PROGRESS | epoch=%u | f=%u | abc=[%u..%u] | ts=%ld\n",
                                epoch, f, base + 1, base + WIN, (long)std::time(nullptr));
                    std::fflush(stdout);
                }
            }
        };
        {
            std::vector<std::thread> ts;
            for (int i = 0; i < nthreads; ++i) ts.emplace_back(qw);
            for (auto &t : ts) t.join();
        }
    }
    return 0;
}
