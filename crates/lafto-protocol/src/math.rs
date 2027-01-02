//! Exact number-theory kernels shared across CPU workers, GPU self-tests, and verifiers.
//!
//! Includes deterministic 64-bit Miller-Rabin primality, A085053 screening, and
//! A000215 divisibility checks (both `u64` and `u128` for `n >= 2^32`).

const SMALL_PRIMES: [u64; 25] = [
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
];

/// Deterministic Miller-Rabin witness bases valid for all `n < 2^64`.
const MR_BASES_U64: [u64; 7] = [2, 325, 9_375, 28_178, 450_775, 9_780_504, 1_795_265_022];

#[inline]
pub fn mul_mod64(a: u64, b: u64, m: u64) -> u64 {
    ((a as u128 * b as u128) % m as u128) as u64
}

#[inline]
pub fn pow_mod64(mut base: u64, mut exp: u64, m: u64) -> u64 {
    if m <= 1 {
        return 0;
    }
    let mut acc = 1u64;
    base %= m;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = mul_mod64(acc, base, m);
        }
        base = mul_mod64(base, base, m);
        exp >>= 1;
    }
    acc
}

/// Deterministic primality test valid for every `u64`.
pub fn is_prime_u64(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for &p in &SMALL_PRIMES {
        if n == p {
            return true;
        }
        if n.is_multiple_of(p) {
            return false;
        }
    }
    if n < 101 * 101 {
        return true;
    }
    let d = n - 1;
    let s = d.trailing_zeros();
    let odd = d >> s;
    for &base in &MR_BASES_U64 {
        let a = base % n;
        if a == 0 {
            continue;
        }
        let mut x = pow_mod64(a, odd, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        let mut composite = true;
        for _ in 1..s {
            x = mul_mod64(x, x, n);
            if x == n - 1 {
                composite = false;
                break;
            }
        }
        if composite {
            return false;
        }
    }
    true
}

/// Returns `true` if `n` survives the A085053 screen up to `k_max`
/// (i.e. NO `1 <= k <= min(n, k_max)` yields a prime `n*k + 1`).
pub fn a085053_is_candidate(n: u64, k_max: u64) -> bool {
    if n == 0 || k_max == 0 {
        return false;
    }
    let limit = n.min(k_max);
    for k in 1..=limit {
        let Some(prod) = n.checked_mul(k) else {
            return false;
        };
        let Some(cand) = prod.checked_add(1) else {
            return false;
        };
        if is_prime_u64(cand) {
            return false;
        }
    }
    true
}

/// Compute `(a * b) % m` for arbitrary `u128` without overflow.
pub fn mul_mod128(mut a: u128, mut b: u128, m: u128) -> u128 {
    if m <= 1 {
        return 0;
    }
    a %= m;
    b %= m;
    if let Some(p) = a.checked_mul(b) {
        return p % m;
    }
    let mut res = 0u128;
    while b > 0 {
        if b & 1 == 1 {
            let diff = m - res;
            res = if a >= diff { a - diff } else { res + a };
        }
        let diff = m - a;
        a = if a >= diff { a - diff } else { a + a };
        b >>= 1;
    }
    res
}

pub fn pow_mod128(mut base: u128, mut exp: u128, m: u128) -> u128 {
    if m <= 1 {
        return 0;
    }
    let mut acc = 1u128;
    base %= m;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = mul_mod128(acc, base, m);
        }
        base = mul_mod128(base, base, m);
        exp >>= 1;
    }
    acc
}

/// Tests whether `((n - 1)^4 - 1) | (2^(n - 1) - 1)` for `n >= 3` (A000215 counterexample screen),
/// using exact 128-bit modular arithmetic so it remains valid well beyond `n >= 2^32`.
pub fn a000215_divides(n: u64) -> bool {
    if n < 3 {
        return false;
    }
    let m = (n - 1) as u128;
    // (m^4 - 1) = (m^2 - 1)(m^2 + 1)
    let Some(m2) = m.checked_mul(m) else {
        return false;
    };
    let Some(d1) = m2.checked_sub(1) else {
        return false;
    };
    let Some(d2) = m2.checked_add(1) else {
        return false;
    };
    // Because gcd(m^2 - 1, m^2 + 1) is 1 (m even) or 2 (m odd), check full product when it fits
    // in u128, otherwise check both factors and power-of-2 valuation.
    if let Some(modulus) = d1.checked_mul(d2) {
        if modulus == 0 {
            return false;
        }
        pow_mod128(2, m, modulus) == 1
    } else {
        // For n > 2^32 + 1, modulus = m^4 - 1 exceeds u128; since 2^m - 1 is odd,
        // even m^4 - 1 (odd m, i.e., even n) can never divide 2^m - 1.
        if m & 1 == 1 {
            return false;
        }
        // For even m, gcd(m^2 - 1, m^2 + 1) = 1, so (m^4 - 1) | (2^m - 1) iff
        // both (m^2 - 1) | (2^m - 1) and (m^2 + 1) | (2^m - 1).
        pow_mod128(2, m, d1) == 1 && pow_mod128(2, m, d2) == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primality_known_values() {
        assert!(!is_prime_u64(0));
        assert!(!is_prime_u64(1));
        assert!(is_prime_u64(2));
        assert!(is_prime_u64(97));
        assert!(!is_prime_u64(561)); // Carmichael number
        assert!(!is_prime_u64(341_550_071_728_321)); // strong pseudoprime to first 7 primes
        assert!(is_prime_u64(18_446_744_073_709_551_557)); // largest u64 prime
    }

    #[test]
    fn a085053_basic_screening() {
        // n=1 -> 1*1+1 = 2 prime (not a candidate)
        assert!(!a085053_is_candidate(1, 512));
        // Even n with k=1: n+1 prime for n=2,4,6,10...
        assert!(!a085053_is_candidate(2, 512));
        // Odd n: n*k+1 is even for odd k; for n=9, k=2 -> 19 prime
        assert!(!a085053_is_candidate(9, 512));
    }

    #[test]
    fn a000215_handles_small_and_above_u32_values() {
        // n=3: m=2, m^4-1=15, 2^2-1=3 -> false
        assert!(!a000215_divides(3));
        // n=5: m=4, m^4-1=255, 2^4-1=15 -> false
        assert!(!a000215_divides(5));
        // For n = 2^32 + 1, m = 2^32, so m^4 - 1 = 2^128 - 1 divides 2^(2^32) - 1 since 128 | 2^32.
        assert!(a000215_divides((1u64 << 32) + 1));
        assert!(!a000215_divides((1u64 << 32) + 2));
        assert!(!a000215_divides((1u64 << 32) + 3));
        assert!(!a000215_divides((1u64 << 40) + 3));
    }

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn next_u128(&mut self) -> u128 {
            ((self.next_u64() as u128) << 64) | (self.next_u64() as u128)
        }

        fn next_nonzero_u64(&mut self) -> u64 {
            let v = self.next_u64();
            if v == 0 {
                1
            } else {
                v
            }
        }

        fn next_nonzero_u128(&mut self) -> u128 {
            let v = self.next_u128();
            if v == 0 {
                1
            } else {
                v
            }
        }
    }

    #[inline]
    fn add_mod64(a: u64, b: u64, m: u64) -> u64 {
        if m <= 1 {
            return 0;
        }
        ((a as u128 + b as u128) % m as u128) as u64
    }

    #[inline]
    fn add_mod128(mut a: u128, mut b: u128, m: u128) -> u128 {
        if m <= 1 {
            return 0;
        }
        a %= m;
        b %= m;
        let diff = m - a;
        if b >= diff {
            b - diff
        } else {
            a + b
        }
    }

    /// Exact schoolbook 128x128 -> 256-bit product `(hi, lo)` used as an independent oracle.
    fn mul_wide_u128(a: u128, b: u128) -> (u128, u128) {
        let mask = 0xFFFF_FFFF_FFFF_FFFFu128;
        let a_lo = a & mask;
        let a_hi = a >> 64;
        let b_lo = b & mask;
        let b_hi = b >> 64;

        let p0 = a_lo * b_lo;
        let p1 = a_lo * b_hi;
        let p2 = a_hi * b_lo;
        let p3 = a_hi * b_hi;

        let mid = (p0 >> 64) + (p1 & mask) + (p2 & mask);
        let lo = (p0 & mask) | (mid << 64);
        let hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
        (hi, lo)
    }

    /// Independent `(a * b) % m` reference via exact 256-bit product + binary long reduction.
    fn mul_mod128_ref_256(a: u128, b: u128, m: u128) -> u128 {
        if m <= 1 {
            return 0;
        }
        let (hi, lo) = mul_wide_u128(a, b);
        let mut rem = hi % m;
        for shift in (0..128).rev() {
            let diff = m - rem;
            rem = if rem >= diff { rem - diff } else { rem + rem };
            if (lo >> shift) & 1 == 1 {
                rem = if rem + 1 == m { 0 } else { rem + 1 };
            }
        }
        rem
    }

    fn is_prime_trial(n: u64) -> bool {
        if n < 2 {
            return false;
        }
        if n == 2 {
            return true;
        }
        if n.is_multiple_of(2) {
            return false;
        }
        let mut d = 3u64;
        while d <= n / d {
            if n.is_multiple_of(d) {
                return false;
            }
            d += 2;
        }
        true
    }

    #[test]
    fn prop_mul_mod64_ring_laws_and_boundary_10k() {
        let mut rng = SplitMix64::new(0x6464_0091_A1B2_C3D4);

        for i in 0..12_000 {
            let (a, b, c, m) = if i % 4 == 0 {
                // Bias 25% of samples near u64::MAX to stress 128-bit intermediate paths.
                (
                    u64::MAX - (rng.next_u64() % 1_024),
                    u64::MAX - (rng.next_u64() % 1_024),
                    u64::MAX - (rng.next_u64() % 1_024),
                    u64::MAX - (rng.next_u64() % 1_024),
                )
            } else {
                (
                    rng.next_u64(),
                    rng.next_u64(),
                    rng.next_u64(),
                    rng.next_nonzero_u64(),
                )
            };

            let ab = mul_mod64(a, b, m);
            let ba = mul_mod64(b, a, m);
            assert_eq!(
                ab, ba,
                "commutativity failed at iter {i}: a={a}, b={b}, m={m}"
            );
            assert!(ab < m, "result not reduced at iter {i}: ab={ab}, m={m}");

            // Exact agreement with mul_mod128
            assert_eq!(
                ab as u128,
                mul_mod128(a as u128, b as u128, m as u128),
                "mul_mod64 vs mul_mod128 mismatch at iter {i}: a={a}, b={b}, m={m}"
            );

            // Associativity: (a * b) * c == a * (b * c) (mod m)
            let lhs_assoc = mul_mod64(ab, c, m);
            let rhs_assoc = mul_mod64(a, mul_mod64(b, c, m), m);
            assert_eq!(
                lhs_assoc, rhs_assoc,
                "associativity failed at iter {i}: a={a}, b={b}, c={c}, m={m}"
            );

            // Distributivity: a * (b + c) == a*b + a*c (mod m)
            let lhs_dist = mul_mod64(a, add_mod64(b, c, m), m);
            let rhs_dist = add_mod64(ab, mul_mod64(a, c, m), m);
            assert_eq!(
                lhs_dist, rhs_dist,
                "distributivity failed at iter {i}: a={a}, b={b}, c={c}, m={m}"
            );
        }

        // Explicit u64::MAX boundary matrix.
        let edges = [0u64, 1, 2, u64::MAX - 2, u64::MAX - 1, u64::MAX];
        for &m in &[
            1u64,
            2,
            3,
            (1u64 << 63) + 1,
            u64::MAX - 58,
            u64::MAX - 1,
            u64::MAX,
        ] {
            for &a in &edges {
                for &b in &edges {
                    let r64 = mul_mod64(a, b, m);
                    let r128 = mul_mod128(a as u128, b as u128, m as u128);
                    assert_eq!(r64 as u128, r128, "edge mismatch: a={a}, b={b}, m={m}");
                }
            }
            if m >= 2 {
                assert_eq!(mul_mod64(m - 1, m - 1, m), 1);
            }
        }
    }

    #[test]
    fn prop_mul_mod128_ring_laws_and_boundary_10k() {
        let mut rng = SplitMix64::new(0x0128_0091_55AA_F00D);

        for i in 0..10_500 {
            let (a, b, c, m) = match i % 5 {
                0 => (
                    // Near u128::MAX to exercise carry/overflow-free Russian peasant branch.
                    u128::MAX - (rng.next_u64() as u128 % 4_096),
                    u128::MAX - (rng.next_u64() as u128 % 4_096),
                    u128::MAX - (rng.next_u64() as u128 % 4_096),
                    u128::MAX - (rng.next_u64() as u128 % 4_096),
                ),
                1 => (
                    // Near 2^64 boundary (checked_mul threshold).
                    (1u128 << 64) + (rng.next_u64() as u128),
                    (1u128 << 64) + (rng.next_u64() as u128),
                    (1u128 << 64) + (rng.next_u64() as u128),
                    (1u128 << 127) + (rng.next_u64() as u128),
                ),
                _ => (
                    rng.next_u128(),
                    rng.next_u128(),
                    rng.next_u128(),
                    rng.next_nonzero_u128(),
                ),
            };

            let ab = mul_mod128(a, b, m);
            let ba = mul_mod128(b, a, m);
            let expected = mul_mod128_ref_256(a, b, m);
            assert_eq!(
                ab, expected,
                "256-bit oracle mismatch at iter {i}: a={a}, b={b}, m={m}"
            );
            assert_eq!(
                ab, ba,
                "commutativity failed at iter {i}: a={a}, b={b}, m={m}"
            );

            // Associativity
            let lhs_assoc = mul_mod128(ab, c, m);
            let rhs_assoc = mul_mod128(a, mul_mod128(b, c, m), m);
            assert_eq!(
                lhs_assoc, rhs_assoc,
                "associativity failed at iter {i}: a={a}, b={b}, c={c}, m={m}"
            );

            // Distributivity
            let lhs_dist = mul_mod128(a, add_mod128(b, c, m), m);
            let rhs_dist = add_mod128(ab, mul_mod128(a, c, m), m);
            assert_eq!(
                lhs_dist, rhs_dist,
                "distributivity failed at iter {i}: a={a}, b={b}, c={c}, m={m}"
            );
        }

        // Explicit u128::MAX boundary matrix (including m = 0, 1, 2, 2^127-1, u128::MAX-159, u128::MAX).
        let moduli = [
            0u128,
            1,
            2,
            (1u128 << 64) + 1,
            (1u128 << 127) - 1,
            u128::MAX - 159,
            u128::MAX - 1,
            u128::MAX,
        ];
        let vals = [
            0u128,
            1,
            2,
            (1u128 << 64) - 1,
            (1u128 << 127),
            u128::MAX - 1,
            u128::MAX,
        ];
        for &m in &moduli {
            for &a in &vals {
                for &b in &vals {
                    assert_eq!(
                        mul_mod128(a, b, m),
                        mul_mod128_ref_256(a, b, m),
                        "u128 boundary mismatch: a={a}, b={b}, m={m}"
                    );
                }
            }
            if m >= 2 {
                assert_eq!(mul_mod128(m - 1, m - 1, m), 1, "(-1)^2 != 1 mod {m}");
            }
        }
    }

    #[test]
    fn prop_pow_mod64_fermat_and_multiplicative_10k() {
        let mut rng = SplitMix64::new(0xFE40_A711_771E_0091);

        // Build a diverse prime pool: small, medium, 32-bit, and near-u64::MAX primes.
        let mut primes: Vec<u64> = vec![
            2,
            3,
            5,
            7,
            11,
            13,
            97,
            1_009,
            65_537,
            1_000_000_007,
            2_147_483_647,
            4_294_967_291,
            (1u64 << 61) - 1,
            u64::MAX - 178,
            u64::MAX - 82,
            u64::MAX - 58,
        ];
        for _ in 0..64 {
            let mut cand = rng.next_u64() | 1;
            if cand < 3 {
                cand = 3;
            }
            while !is_prime_u64(cand) {
                cand = cand.wrapping_add(2);
                if cand < 3 {
                    cand = 3;
                }
            }
            primes.push(cand);
        }

        // Fermat's Little Theorem over 10,500 randomized (a, p) pairs.
        for i in 0..10_500 {
            let p = primes[i % primes.len()];
            let mut a = rng.next_u64();
            if a.is_multiple_of(p) {
                a = a.wrapping_add(1);
            }
            assert_eq!(
                pow_mod64(a, p - 1, p),
                1,
                "Fermat's Little Theorem failed at iter {i}: a={a}, p={p}"
            );
            assert_eq!(
                pow_mod64(a, p, p),
                a % p,
                "a^p == a (mod p) failed at iter {i}: a={a}, p={p}"
            );
        }

        // Multiplicative identity a^(e1 + e2) == a^e1 * a^e2 (mod m) over 12,000 triples.
        for i in 0..12_000 {
            let a = rng.next_u64();
            let e1 = rng.next_u64() >> 1; // guarantees e1 + e2 does not overflow u64
            let e2 = rng.next_u64() >> 1;
            let m = if i % 100 == 0 {
                1
            } else {
                rng.next_nonzero_u64()
            };

            let lhs = pow_mod64(a, e1 + e2, m);
            let rhs = mul_mod64(pow_mod64(a, e1, m), pow_mod64(a, e2, m), m);
            assert_eq!(
                lhs, rhs,
                "pow multiplicative identity failed at iter {i}: a={a}, e1={e1}, e2={e2}, m={m}"
            );
            assert_eq!(pow_mod64(a, 0, m), if m <= 1 { 0 } else { 1 });
            assert_eq!(pow_mod64(a, 1, m), if m <= 1 { 0 } else { a % m });
        }

        // Degenerate moduli 0 and 1 always return 0.
        assert_eq!(pow_mod64(123, 456, 0), 0);
        assert_eq!(pow_mod64(123, 0, 0), 0);
        assert_eq!(pow_mod64(123, 456, 1), 0);
        assert_eq!(pow_mod64(123, 0, 1), 0);
    }

    #[test]
    fn prop_is_prime_u64_exhaustive_50k_and_pseudoprimes() {
        // Exhaustive agreement with trial division for all 0..=50_000.
        for n in 0..=50_000u64 {
            assert_eq!(
                is_prime_u64(n),
                is_prime_trial(n),
                "primality mismatch against trial division at n={n}"
            );
        }

        // Carmichael numbers (composite despite passing Fermat test for all coprime bases).
        let carmichael = [
            561u64, 1_105, 1_729, 2_465, 2_821, 6_601, 8_911, 10_585, 15_841, 29_341, 41_041,
            46_657, 52_633, 62_745, 63_973, 75_361, 101_101, 115_921, 126_217, 162_401, 172_081,
            188_461, 252_601, 278_545, 294_409, 314_821, 334_153, 340_561, 399_001, 410_041,
            449_065, 488_881, 512_461, 825_265,
        ];
        for &c in &carmichael {
            assert!(
                !is_prime_u64(c),
                "Carmichael number {c} falsely marked prime"
            );
        }

        // Classic strong pseudoprimes defeating smaller deterministic Miller-Rabin base sets.
        let strong_pseudoprimes = [
            2_047u64,                  // spsp(2)
            1_373_653,                 // spsp(2, 3)
            25_326_001,                // spsp(2, 3, 5)
            3_215_031_751,             // spsp(2, 3, 5, 7)
            4_759_123_141,             // spsp(2, 7, 61)
            1_122_004_669_633,         // spsp(2, 13, 23, 1662803)
            2_152_302_898_747,         // spsp(2..11)
            3_474_749_660_383,         // spsp(2..13)
            341_550_071_728_321,       // spsp(2..17)
            3_825_123_056_546_413_051, // spsp(2..23)
        ];
        for &sp in &strong_pseudoprimes {
            assert!(
                !is_prime_u64(sp),
                "strong pseudoprime {sp} falsely marked prime"
            );
        }

        // Known large primes up to the largest u64 prime.
        let known_large_primes = [
            (1u64 << 31) - 1,
            (1u64 << 61) - 1,
            u64::MAX - 178,
            u64::MAX - 82,
            u64::MAX - 58,
        ];
        for &p in &known_large_primes {
            assert!(is_prime_u64(p), "known prime {p} falsely marked composite");
        }

        // 12,000 randomized non-trivial composite products across the full u64 range.
        let mut rng = SplitMix64::new(0xC000_0517_E123_4567);
        for i in 0..12_000 {
            let a = (rng.next_u64() & 0xFFFF_FFFF).max(2);
            let b = (rng.next_u64() & 0xFFFF_FFFF).max(2);
            if let Some(prod) = a.checked_mul(b) {
                assert!(
                    !is_prime_u64(prod),
                    "composite product {a} * {b} = {prod} falsely marked prime at iter {i}"
                );
            }
        }
    }

    #[test]
    fn prop_a000215_fermat_identity_and_non_solutions() {
        // For Fermat powers n = 2^k + 1 (k in 3..=62):
        // m = 2^k, m^4 - 1 = 2^(4k) - 1 divides 2^(2^k) - 1 iff (4k) | 2^k.
        let mut solutions_k = Vec::new();
        for k in 3u32..=62 {
            let m = 1u64 << k;
            let n = m + 1;
            let expected = m.is_multiple_of(4 * (k as u64));
            let actual = a000215_divides(n);
            assert_eq!(
                actual, expected,
                "a000215 algebraic identity failed for k={k} (n={n})"
            );
            if actual {
                solutions_k.push(k);
            }

            // Immediate neighbors of 2^k + 1 are non-solutions.
            assert!(
                !a000215_divides(n - 1),
                "even neighbor n-1 failed for k={k}"
            );
            assert!(
                !a000215_divides(n + 1),
                "even neighbor n+1 failed for k={k}"
            );
            assert!(!a000215_divides(n + 2), "odd neighbor n+2 failed for k={k}");
            if k >= 4 {
                assert!(!a000215_divides(n - 2), "odd neighbor n-2 failed for k={k}");
            }
        }
        assert_eq!(solutions_k, vec![4, 8, 16, 32]);

        // Small boundary values n < 3.
        assert!(!a000215_divides(0));
        assert!(!a000215_divides(1));
        assert!(!a000215_divides(2));

        // 10,000+ randomized even n >= 4 (both below and above 2^32): odd m implies even m^4 - 1,
        // which can never divide odd 2^m - 1.
        let mut rng = SplitMix64::new(0xA000_0215_E7E0_0091);
        for i in 0..10_500 {
            let n = match i % 3 {
                0 => ((rng.next_u64() & 0x7FFF_FFFE) + 4) & !1, // even in [4, 2^31 + 2]
                1 => ((1u64 << 32) + (rng.next_u64() & 0x0FFF_FFFE) + 2) & !1, // even above 2^32
                _ => (rng.next_u64().max(4)) & !1,              // full u64 even
            };
            assert!(
                !a000215_divides(n),
                "even n={n} must never satisfy a000215_divides (iter {i})"
            );
        }

        // Cross-check full-product branch against coprime factored branch for odd n below 2^31.
        for i in 0..1_000 {
            let n = ((rng.next_u64() & 0x7FFF_FFFE) + 3) | 1;
            let m = (n - 1) as u128;
            let m2 = m * m;
            let factored = pow_mod128(2, m, m2 - 1) == 1 && pow_mod128(2, m, m2 + 1) == 1;
            assert_eq!(
                a000215_divides(n),
                factored,
                "full-product vs factored branch diverged at n={n} (iter {i})"
            );
        }
    }
}
