// Shared Metal/OpenCL shader arithmetic; input multiplication is bounded on host.
#ifdef __METAL_VERSION__
#define MUL_HI64(a, b) mulhi((a), (b))
#else
#define MUL_HI64(a, b) mul_hi((a), (b))
#endif

typedef struct {
    ulong hi;
    ulong lo;
} u128_t;

// Exact 128-bit by 64-bit remainder: returns (hi * 2^64 + lo) % v.
// Requires v > 0 and hi < v. Uses Knuth / Hacker's Delight 2-by-1 division (O(1)).
inline ulong u128_mod_u64(ulong hi, ulong lo, ulong v) {
    const ulong B = 4294967296UL;
    uint s = (uint)clz(v);
    ulong vn = v << s;
    ulong vn1 = vn >> 32;
    ulong vn0 = vn & 0xFFFFFFFFUL;

    ulong un32 = (s > 0U) ? ((hi << s) | (lo >> (64U - s))) : hi;
    ulong un10 = lo << s;
    ulong un1 = un10 >> 32;
    ulong un0 = un10 & 0xFFFFFFFFUL;

    ulong q1 = un32 / vn1;
    ulong rhat = un32 - q1 * vn1;
    while (q1 >= B || q1 * vn0 > B * rhat + un1) {
        q1 -= 1UL;
        rhat += vn1;
        if (rhat >= B) break;
    }
    ulong un21 = un32 * B + un1 - q1 * vn;

    ulong q0 = un21 / vn1;
    rhat = un21 - q0 * vn1;
    while (q0 >= B || q0 * vn0 > B * rhat + un0) {
        q0 -= 1UL;
        rhat += vn1;
        if (rhat >= B) break;
    }
    return (un21 * B + un0 - q0 * vn) >> s;
}

// Compute -n^{-1} mod 2^64 for odd n via 5 Newton-Raphson iterations.
inline ulong mont_inv(ulong n) {
    ulong inv = n;
    inv *= 2UL - n * inv;
    inv *= 2UL - n * inv;
    inv *= 2UL - n * inv;
    inv *= 2UL - n * inv;
    inv *= 2UL - n * inv;
    return 0UL - inv;
}

// Exact 64-bit Montgomery multiplication: returns (a * b * 2^{-64}) mod n.
// Requires odd n > 0, a < n, b < n, and n_inv = -n^{-1} mod 2^64.
inline ulong mont_mul(ulong a, ulong b, ulong n, ulong n_inv) {
    ulong lo = a * b;
    ulong hi = MUL_HI64(a, b);
    ulong q = lo * n_inv;
    ulong q_hi = MUL_HI64(q, n);
    ulong carry = (lo != 0UL) ? 1UL : 0UL;
    ulong s1 = hi + carry;
    ulong c1 = (s1 < hi) ? 1UL : 0UL;
    ulong res = s1 + q_hi;
    ulong c2 = (res < s1) ? 1UL : 0UL;
    if ((c1 | c2) != 0UL || res >= n) {
        res -= n;
    }
    return res;
}

// Montgomery modular exponentiation: returns base_m^e in Montgomery domain.
inline ulong mont_pow(ulong base_m, ulong e, ulong n, ulong n_inv, ulong one_m) {
    ulong r = one_m;
    while (e > 0UL) {
        if ((e & 1UL) != 0UL) r = mont_mul(r, base_m, n, n_inv);
        base_m = mont_mul(base_m, base_m, n, n_inv);
        e >>= 1;
    }
    return r;
}

// Fast exact 64-bit modular multiplication for all u64 inputs (odd and even m).
inline ulong mulmod(ulong a, ulong b, ulong m) {
    if (m <= 1UL) return 0UL;
    a %= m;
    b %= m;
    if ((a | b) < 4294967296UL) return (a * b) % m;
    ulong lo = a * b;
    ulong hi = MUL_HI64(a, b);
    return u128_mod_u64(hi, lo, m);
}

// Exact 64-bit modular exponentiation; uses Montgomery multiplication for odd m
// and fast mulhi-based reduction for even m.
inline ulong powmod(ulong a, ulong e, ulong m) {
    if (m <= 1UL) return 0UL;
    a %= m;
    if ((m & 1UL) != 0UL) {
        ulong n_inv = mont_inv(m);
        ulong one_m = (0UL - m) % m;
        ulong r2 = u128_mod_u64(one_m, 0UL, m);
        ulong a_m = mont_mul(a, r2, m, n_inv);
        ulong r_m = mont_pow(a_m, e, m, n_inv, one_m);
        return mont_mul(r_m, 1UL, m, n_inv);
    }
    ulong r = 1UL;
    while (e > 0UL) {
        if ((e & 1UL) != 0UL) r = mulmod(r, a, m);
        a = mulmod(a, a, m);
        e >>= 1;
    }
    return r;
}

inline bool prime(ulong n) {
    if (n < 2UL) return false;
    if ((n & 1UL) == 0UL) return n == 2UL;
    // 25-prime small wheel prefilter (2 handled above, 3..97 below).
    const ulong small[24] = {
        3UL, 5UL, 7UL, 11UL, 13UL, 17UL, 19UL, 23UL,
        29UL, 31UL, 37UL, 41UL, 43UL, 47UL, 53UL, 59UL,
        61UL, 67UL, 71UL, 73UL, 79UL, 83UL, 89UL, 97UL
    };
    for (uint i = 0U; i < 24U; i++) {
        if (n == small[i]) return true;
        if (n % small[i] == 0UL) return false;
    }
    if (n < 10201UL) return true;

    ulong d = n - 1UL;
    uint s = 0U;
    while ((d & 1UL) == 0UL) {
        d >>= 1;
        s++;
    }
    ulong n_inv = mont_inv(n);
    ulong one_m = (0UL - n) % n;
    ulong r2 = u128_mod_u64(one_m, 0UL, n);
    ulong neg_one_m = n - one_m;
    const ulong bases[7] = {2UL, 325UL, 9375UL, 28178UL, 450775UL, 9780504UL, 1795265022UL};
    for (uint i = 0U; i < 7U; i++) {
        ulong a = (bases[i] < n) ? bases[i] : (bases[i] % n);
        if (a == 0UL) continue;
        ulong x = mont_pow(mont_mul(a, r2, n, n_inv), d, n, n_inv, one_m);
        if (x == one_m || x == neg_one_m) continue;
        bool pass = false;
        for (uint j = 1U; j < s; j++) {
            x = mont_mul(x, x, n, n_inv);
            if (x == neg_one_m) {
                pass = true;
                break;
            }
        }
        if (!pass) return false;
    }
    return true;
}

inline bool u128_ge(u128_t a, u128_t b) {
    return (a.hi > b.hi) || (a.hi == b.hi && a.lo >= b.lo);
}

inline u128_t u128_add(u128_t a, u128_t b) {
    u128_t r;
    r.lo = a.lo + b.lo;
    r.hi = a.hi + b.hi + ((r.lo < a.lo) ? 1UL : 0UL);
    return r;
}

inline u128_t u128_sub(u128_t a, u128_t b) {
    u128_t r;
    ulong borrow = (a.lo < b.lo) ? 1UL : 0UL;
    r.lo = a.lo - b.lo;
    r.hi = a.hi - b.hi - borrow;
    return r;
}

inline u128_t u128_addmod(u128_t a, u128_t b, u128_t m) {
    u128_t diff = u128_sub(m, a);
    return u128_ge(b, diff) ? u128_sub(b, diff) : u128_add(a, b);
}

// One 2-limb CIOS Montgomery step: t = ((t + ai * b) + q * m) / 2^64, reduced mod m.
// Requires t < m, b < m, odd m, m_inv = -m.lo^{-1} mod 2^64.
inline u128_t mont_step128(u128_t t, ulong ai, u128_t b, u128_t m, ulong m_inv) {
    ulong p0_lo = ai * b.lo;
    ulong p0_hi = MUL_HI64(ai, b.lo);
    ulong p1_lo = ai * b.hi;
    ulong p1_hi = MUL_HI64(ai, b.hi);

    ulong t0 = t.lo + p0_lo;
    ulong c0 = (t0 < t.lo) ? 1UL : 0UL;
    ulong mid = p0_hi + c0;
    ulong s1 = t.hi + mid;
    ulong c1 = (s1 < t.hi) ? 1UL : 0UL;
    ulong t1 = s1 + p1_lo;
    ulong c2 = (t1 < s1) ? 1UL : 0UL;
    ulong t2 = p1_hi + c1 + c2;

    ulong q = t0 * m_inv;
    ulong q0_hi = MUL_HI64(q, m.lo);
    ulong q_carry = (t0 != 0UL) ? 1UL : 0UL;
    ulong q_mid = q0_hi + q_carry;
    ulong q1_lo = q * m.hi;
    ulong q1_hi = MUL_HI64(q, m.hi);

    ulong u1 = t1 + q_mid;
    ulong k1 = (u1 < t1) ? 1UL : 0UL;
    ulong r0 = u1 + q1_lo;
    ulong k2 = (r0 < u1) ? 1UL : 0UL;
    ulong carry1 = k1 + k2;

    ulong u2 = t2 + q1_hi;
    ulong k3 = (u2 < t2) ? 1UL : 0UL;
    ulong r1 = u2 + carry1;
    ulong k4 = (r1 < u2) ? 1UL : 0UL;
    ulong r2 = k3 + k4;

    u128_t res;
    res.hi = r1;
    res.lo = r0;
    if (r2 != 0UL || u128_ge(res, m)) {
        res = u128_sub(res, m);
    }
    return res;
}

inline u128_t mont_mul128(u128_t a, u128_t b, u128_t m, ulong m_inv) {
    u128_t t;
    t.hi = 0UL;
    t.lo = 0UL;
    t = mont_step128(t, a.lo, b, m, m_inv);
    t = mont_step128(t, a.hi, b, m, m_inv);
    return t;
}

// Tests whether 2^exp == 1 (mod m) for odd 128-bit m with m.hi > 0 and exp > 0.
inline bool a000215_pow2_eq1_128(ulong exp, u128_t m) {
    ulong m_inv = mont_inv(m.lo);
    uint s = (uint)clz(m.hi);
    // 2^(127 - s) < m because m.hi has bit (63 - s) set and m is odd.
    u128_t one_m;
    one_m.hi = 1UL << (63U - s);
    one_m.lo = 0UL;
    for (uint i = 0U; i <= s; i++) {
        one_m = u128_addmod(one_m, one_m, m);
    }
    u128_t r = one_m;
    uint bits = 64U - (uint)clz(exp);
    for (uint i = 0U; i < bits; i++) {
        uint bit = bits - 1U - i;
        r = mont_mul128(r, r, m, m_inv);
        if (((exp >> bit) & 1UL) != 0UL) {
            r = u128_addmod(r, r, m);
        }
    }
    return (r.hi == one_m.hi) && (r.lo == one_m.lo);
}

// GPU A000215 divisibility screen: tests whether ((n-1)^4 - 1) | (2^(n-1) - 1)
// using exact 64-bit / 2x u64 arithmetic across both n < 2^32 and n >= 2^32.
inline uint a000215_screen(ulong n) {
    if (n < 3UL) return 0U;
    ulong m = n - 1UL;
    // 2^m - 1 is always odd for m >= 2; odd m makes m^4 - 1 even, which cannot divide it.
    if ((m & 1UL) != 0UL) return 0U;
    // For even m, gcd(m^2 - 1, m^2 + 1) = 1, so (m^4 - 1) | (2^m - 1) iff
    // both (m^2 - 1) | (2^m - 1) and (m^2 + 1) | (2^m - 1).
    if (m < 4294967296UL) {
        ulong m2 = m * m;
        ulong d1 = m2 - 1UL;
        ulong d2 = m2 + 1UL;
        return (powmod(2UL, m, d1) == 1UL && powmod(2UL, m, d2) == 1UL) ? 1U : 0U;
    }
    u128_t m2;
    m2.lo = m * m;
    m2.hi = MUL_HI64(m, m);
    u128_t one;
    one.hi = 0UL;
    one.lo = 1UL;
    u128_t d1 = u128_sub(m2, one);
    u128_t d2 = u128_add(m2, one);
    bool ok1 = (d1.hi == 0UL) ? (powmod(2UL, m, d1.lo) == 1UL) : a000215_pow2_eq1_128(m, d1);
    if (!ok1) return 0U;
    return a000215_pow2_eq1_128(m, d2) ? 1U : 0U;
}

inline uint screen(ulong n, ulong cap) {
    if (n < 2UL || cap == 0UL) return 0U;
    ulong lim = n < cap ? n : cap;
    ulong step = (n & 1UL) ? 2UL : 1UL;
    for (ulong k = step; k <= lim; k += step) {
        if (prime(n * k + 1UL)) return 0U;
    }
    return 1U;
}
