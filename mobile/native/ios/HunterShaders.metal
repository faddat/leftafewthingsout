// Native iOS Apple Metal Compute Shaders v3 (A-series / M-series GPUs)
// Optimization Pass #2:
//   - Single-instruction fast path in mul_mod64 when (a | b) < 2^32 (zero loop!).
//   - Hardware ctz(d) bit-scan replaces while-loop in Miller-Rabin exponent factorization.
//   - Incremental cand += step_n eliminates per-iteration 64-bit multiply in mobile_hunt_a085053.
//   - Expanded 12-prime unrolled wheel prefilter (2..37) rejects >85% of composites pre-MR.
#include <metal_stdlib>
using namespace metal;

inline ulong mul_mod64(ulong a, ulong b, ulong m) {
    a %= m;
    b %= m;
    if ((a | b) < 4294967296UL) return (a * b) % m;
    ulong res = 0;
    while (b > 0) {
        if (b & 1UL) {
            ulong diff = m - res;
            res = (a >= diff) ? (a - diff) : (res + a);
        }
        ulong diff2 = m - a;
        a = (a >= diff2) ? (a - diff2) : (a + a);
        b >>= 1;
    }
    return res;
}

inline ulong pow_mod64(ulong a, ulong e, ulong m) {
    ulong r = 1UL % m;
    a %= m;
    while (e > 0) {
        if (e & 1UL) r = mul_mod64(r, a, m);
        a = mul_mod64(a, a, m);
        e >>= 1;
    }
    return r;
}

inline bool is_prime_mr(ulong n) {
    if (n < 2UL) return false;
    if ((n & 1UL) == 0UL) return n == 2UL;
    if (n % 3UL == 0UL) return n == 3UL;
    if (n % 5UL == 0UL) return n == 5UL;
    if (n % 7UL == 0UL) return n == 7UL;
    if (n % 11UL == 0UL) return n == 11UL;
    if (n % 13UL == 0UL) return n == 13UL;
    if (n % 17UL == 0UL) return n == 17UL;
    if (n % 19UL == 0UL) return n == 19UL;
    if (n % 23UL == 0UL) return n == 23UL;
    if (n % 29UL == 0UL) return n == 29UL;
    if (n % 31UL == 0UL) return n == 31UL;
    if (n % 37UL == 0UL) return n == 37UL;

    ulong nm1 = n - 1UL;
    uint s = (uint)ctz(nm1);
    ulong d = nm1 >> s;
    const ulong bases[4] = {2UL, 325UL, 9375UL, 28178UL};
    for (int i = 0; i < 4; ++i) {
        ulong a = bases[i] % n;
        if (a == 0UL) continue;
        ulong x = pow_mod64(a, d, n);
        if (x == 1UL || x == nm1) continue;
        bool comp = true;
        for (uint r = 1; r < s; ++r) {
            x = mul_mod64(x, x, n);
            if (x == nm1) { comp = false; break; }
        }
        if (comp) return false;
    }
    return true;
}

kernel void mobile_hunt_a000215(
    constant ulong &base_n [[buffer(0)]],
    device atomic_uint *hit_count [[buffer(1)]],
    device ulong *hits [[buffer(2)]],
    uint gid [[thread_position_in_grid]])
{
    ulong n = base_n + 2UL * (ulong)gid;
    ulong k = n - 1UL;
    if ((k & (k - 1UL)) == 0UL) return;
    ulong d2 = k * k + 1UL;
    if (d2 == 0UL || pow_mod64(2UL, k, d2) != 1UL) return;
    ulong d1 = k * k - 1UL;
    if (d1 == 0UL || pow_mod64(2UL, k, d1) != 1UL) return;
    uint idx = atomic_fetch_add_explicit(hit_count, 1u, memory_order_relaxed);
    if (idx < 64u) hits[idx] = n;
}

kernel void mobile_hunt_a085053(
    constant ulong &base_n [[buffer(0)]],
    device atomic_uint *hit_count [[buffer(1)]],
    device ulong *hits [[buffer(2)]],
    uint gid [[thread_position_in_grid]])
{
    ulong n = base_n + (ulong)gid;
    ulong oddN = n & 1UL;
    ulong step = oddN ? 2UL : 1UL;
    ulong start = oddN ? 2UL : 1UL;
    ulong stepN = oddN ? (n << 1UL) : n;
    ulong cand = (oddN ? stepN : n) + 1UL;
    ulong lim = (n < 512UL) ? n : 512UL;
    for (ulong k = start; k <= lim; k += step) {
        if (is_prime_mr(cand)) return;
        cand += stepN;
    }
    uint idx = atomic_fetch_add_explicit(hit_count, 1u, memory_order_relaxed);
    if (idx < 64u) hits[idx] = n;
}
