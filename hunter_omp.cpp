// 0-Token 16-Core OpenMP Counterexample Hunter for Left to Solve (open-math-agents)
// Runs at `nice -n 15` on Linux (onnig@192.168.18.214, 16-thread i5-12600K) alongside Lean 4 slots,
// saturating all spare CPU cores to hunt concrete OMA.disproof witnesses across open liquid full roots:
//   1. oeis-a155904 (36 pts): odd m >= 15 != p + 2^x + 5*2^y (odd prime p, x>=1, y>=1)
//   2. oeis-a077028 (33 pts): n not in {0,1,6,30,54} with NO k <= n making k*(n-k)+1 prime
//   3. oeis-a085053 (32 pts): n > 0 with NO 1 <= k <= n making n*k+1 prime
//   4. oeis-a000215 (40 pts): non-Fermat n > 5 with ((n-1)^4 - 1) | (2^(n-1) - 1)
//
// Compile: g++ -O3 -march=native -fopenmp hunter_omp.cpp -o hunter_omp
// Run:     nice -n 15 ./hunter_omp >> hits.log 2>&1

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <ctime>
#include <omp.h>
#include <vector>

using u64 = uint64_t;
using u128 = __uint128_t;

static inline u64 mul_mod(u64 a, u64 b, u64 m) {
    return (u64)((u128)a * b % m);
}

static inline u64 pow_mod(u64 a, u64 e, u64 m) {
    u64 r = 1 % m;
    a %= m;
    while (e) {
        if (e & 1) r = mul_mod(r, a, m);
        a = mul_mod(a, a, m);
        e >>= 1;
    }
    return r;
}

// Deterministic Miller-Rabin for all 64-bit unsigned integers
static bool is_prime_u64(u64 n) {
    if (n < 2) return false;
    static const u64 small_p[] = {2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37};
    for (u64 p : small_p) {
        if (n == p) return true;
        if (n % p == 0) return false;
    }
    u64 d = n - 1;
    int s = __builtin_ctzll(d);
    d >>= s;
    static const u64 bases[] = {2, 325, 9375, 28178, 450775, 9780504, 1795265022};
    for (u64 a : bases) {
        if (a % n == 0) continue;
        u64 x = pow_mod(a, d, n);
        if (x == 1 || x == n - 1) continue;
        bool comp = true;
        for (int r = 1; r < s; ++r) {
            x = mul_mod(x, x, n);
            if (x == n - 1) {
                comp = false;
                break;
            }
        }
        if (comp) return false;
    }
    return true;
}

static inline u128 mul_mod128(u128 a, u128 b, u128 m) {
    // Russian peasant / shift-add mod for arbitrary 128-bit modulus (used only when m > 2^64)
    u128 res = 0;
    a %= m;
    while (b) {
        if (b & 1) {
            res += a;
            if (res >= m) res -= m;
        }
        a <<= 1;
        if (a >= m) a -= m;
        b >>= 1;
    }
    return res;
}

static bool check_a000215_div(u64 n) {
    // Check if ((n-1)^4 - 1) | (2^(n-1) - 1) for non-Fermat n > 5
    u64 k = n - 1;
    if ((k & (k - 1)) == 0) {
        int e = __builtin_ctzll(k);
        if (e > 1 && (e & (e - 1)) == 0) return false; // actual Fermat number 2^(2^j)+1
    }
    // Quick filter: (k^2 - 1) | (2^k - 1) and (k^2 + 1) | (2^k - 1)
    u64 d1 = k * k - 1;
    u64 d2 = k * k + 1;
    if (d1 == 0 || d2 == 0) return false;
    if (pow_mod(2, k, d2) != 1) return false;
    if (pow_mod(2, k, d1) != 1) return false;
    // Full modulus m = (n-1)^4 - 1 = d1 * d2
    u128 m = (u128)d1 * (u128)d2;
    u128 r = 1, base = 2;
    u64 e = k;
    while (e) {
        if (e & 1) r = mul_mod128(r, base, m);
        base = mul_mod128(base, base, m);
        e >>= 1;
    }
    return r == 1;
}

static void log_hit(const char *pid, int pts, const char *detail) {
    #pragma omp critical
    {
        std::time_t now = std::time(nullptr);
        std::printf("HIT_CONFIRMED | ts=%ld | id=%s | pts=%d | %s\n", (long)now, pid, pts, detail);
        std::fflush(stdout);
    }
}

int main() {
    int nthreads = omp_get_max_threads();
    std::printf("HUNTER_OMP_START | threads=%d | ts=%ld\n", nthreads, (long)std::time(nullptr));
    std::fflush(stdout);

    // Continuous multi-target chunked sweep (16 threads, 100% CPU utilization when idle, nice -n 15)
    u64 block = 0;
    const u64 STRIDE_A155904 = 2'000'000ULL;
    const u64 STRIDE_A077028 = 200'000ULL;
    const u64 STRIDE_A085053 = 200'000ULL;
    const u64 STRIDE_A000215 = 1'000'000ULL;

    while (true) {
        u64 t0 = (u64)std::time(nullptr);

        // 1. oeis-a155904 (36 pts): odd m = p + 2^x + 5*2^y
        u64 m_lo = 15 + block * STRIDE_A155904;
        if ((m_lo & 1) == 0) m_lo++;
        u64 m_hi = m_lo + STRIDE_A155904;
        #pragma omp parallel for schedule(dynamic, 4096)
        for (u64 m = m_lo; m < m_hi; m += 2) {
            bool ok = false;
            for (u64 p2 = 2; p2 < m && !ok; p2 <<= 1) {
                u64 rem = m - p2;
                for (u64 q5 = 10; q5 < rem; q5 <<= 1) {
                    u64 p = rem - q5;
                    if (p >= 3 && (p & 1) && is_prime_u64(p)) {
                        ok = true;
                        break;
                    }
                }
            }
            if (!ok) {
                char buf[128];
                std::snprintf(buf, sizeof(buf), "m=%llu", (unsigned long long)m);
                log_hit("oeis-a155904", 36, buf);
            }
        }

        // 2. oeis-a077028 (33 pts): exists k <= n, prime(k*(n-k)+1)
        u64 n7_lo = 55 + block * STRIDE_A077028;
        u64 n7_hi = n7_lo + STRIDE_A077028;
        #pragma omp parallel for schedule(dynamic, 1024)
        for (u64 n = n7_lo; n < n7_hi; ++n) {
            bool ok = false;
            u64 half = n / 2;
            for (u64 k = 1; k <= half; ++k) {
                if (is_prime_u64(k * (n - k) + 1)) {
                    ok = true;
                    break;
                }
            }
            if (!ok) {
                char buf[128];
                std::snprintf(buf, sizeof(buf), "n=%llu", (unsigned long long)n);
                log_hit("oeis-a077028", 33, buf);
            }
        }

        // 3. oeis-a085053 (32 pts): exists 1 <= k <= n, prime(n*k+1) (n=1 -> k=1 gives 2, prime; start at n=2)
        u64 n8_lo = 2 + block * STRIDE_A085053;
        u64 n8_hi = n8_lo + STRIDE_A085053;
        #pragma omp parallel for schedule(dynamic, 1024)
        for (u64 n = n8_lo; n < n8_hi; ++n) {
            bool ok = false;
            u64 step = (n & 1) ? 2 : 1;
            u64 start = (n & 1) ? 2 : 1;
            for (u64 k = start; k <= n; k += step) {
                if (is_prime_u64(n * k + 1)) {
                    ok = true;
                    break;
                }
            }
            if (!ok) {
                char buf[128];
                std::snprintf(buf, sizeof(buf), "n=%llu", (unsigned long long)n);
                log_hit("oeis-a085053", 32, buf);
            }
        }

        // 4. oeis-a000215 (40 pts): non-Fermat n > 5 with ((n-1)^4 - 1) | (2^(n-1) - 1)
        u64 n2_lo = 7 + block * STRIDE_A000215;
        if ((n2_lo & 1) == 0) n2_lo++;
        u64 n2_hi = n2_lo + STRIDE_A000215;
        #pragma omp parallel for schedule(dynamic, 2048)
        for (u64 n = n2_lo; n < n2_hi; n += 2) {
            if (check_a000215_div(n)) {
                char buf[128];
                std::snprintf(buf, sizeof(buf), "n=%llu (Fermat pseudotest counterexample)", (unsigned long long)n);
                log_hit("oeis-a000215", 40, buf);
            }
        }

        u64 dt = (u64)std::time(nullptr) - t0;
        std::printf("PROGRESS | block=%llu | a155904<=%llu | a077028<=%llu | a085053<=%llu | a000215<=%llu | sec=%llu\n",
                    (unsigned long long)block,
                    (unsigned long long)m_hi,
                    (unsigned long long)n7_hi,
                    (unsigned long long)n8_hi,
                    (unsigned long long)n2_hi,
                    (unsigned long long)dt);
        std::fflush(stdout);
        block++;
    }
    return 0;
}
