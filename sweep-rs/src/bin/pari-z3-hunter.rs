//! Pure Rust port of the three bounded elementary arithmetic searches.
//! Binary and GP_* log names are retained for compatibility.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use lafto_sweep::{log, parent_dir, timestamp};
use num_bigint::BigUint;
use std::{error::Error, io, path::{Path, PathBuf}, thread, time::Duration};

struct Limits { brocard_max: u32, prime_max: u64, fermat_max_m: u32, fermat_max_k: u64 }

fn pow_mod(mut base: u64, mut exponent: u64, modulus: u64) -> u64 {
    if modulus <= 1 {
        return 0;
    }
    let mut result = 1;
    base %= modulus;
    while exponent != 0 {
        if exponent & 1 != 0 { result = ((result as u128 * base as u128) % modulus as u128) as u64; }
        base = ((base as u128 * base as u128) % modulus as u128) as u64;
        exponent >>= 1;
    }
    result
}

// Established deterministic Miller-Rabin witness set for unsigned 64-bit inputs.
// This search's candidates are below 2^51; u128 multiplication is exact.
fn is_prime(n: u64) -> bool {
    if n < 2 { return false; }
    for p in [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if n.is_multiple_of(p) { return n == p; }
    }
    let shifts = (n - 1).trailing_zeros();
    let odd = (n - 1) >> shifts;
    for witness in [2, 325, 9_375, 28_178, 450_775, 9_780_504, 1_795_265_022] {
        let base = witness % n;
        if base == 0 { continue; }
        let mut x = pow_mod(base, odd, n);
        if x == 1 || x == n - 1 { continue; }
        let mut passed = false;
        for _ in 1..shifts {
            x = ((x as u128 * x as u128) % n as u128) as u64;
            if x == n - 1 { passed = true; break; }
        }
        if !passed { return false; }
    }
    true
}

fn brocard(path: &Path, limit: u32) -> io::Result<()> {
    let mut factorial = BigUint::from(5_040u32);
    for n in 8..=limit {
        factorial *= n;
        let candidate = &factorial + 1u32;
        let root = candidate.sqrt();
        if &root * &root == candidate {
            log(path, &format!("HIT_CONFIRMED | id=brocard-ramanujan | pts=60 | n={n}"))?;
        }
        if n % 2_000 == 0 { log(path, &format!("GP_PROGRESS | task=brocard | n={n}"))?; }
    }
    Ok(())
}

fn wieferich_mirimanoff(path: &Path, limit: u64) -> io::Result<()> {
    // One bit per odd integer: about 12 MiB at the original cap.
    let mut composite = vec![0u64; ((limit / 2 + 1).div_ceil(64)) as usize];
    composite[0] |= 1;
    let mut p = 3;
    while p <= limit / p {
        let bit = p >> 1;
        if composite[(bit >> 6) as usize] & (1u64 << (bit & 63)) == 0 {
            for n in (p * p..=limit).step_by((2 * p) as usize) {
                let bit = n >> 1;
                composite[(bit >> 6) as usize] |= 1u64 << (bit & 63);
            }
        }
        p += 2;
    }
    let mut count = 0;
    for p in (3_513..=limit).step_by(2) {
        let bit = p >> 1;
        if composite[(bit >> 6) as usize] & (1u64 << (bit & 63)) != 0 { continue; }
        let Some(modulus) = p.checked_mul(p) else { break; };
        if pow_mod(2, p - 1, modulus) == 1 {
            log(path, &format!("HIT_CONFIRMED | id=wieferich-prime | pts=50 | p={p}"))?;
        }
        if p != 11 && p != 1_006_003 && pow_mod(3, p - 1, modulus) == 1 {
            log(path, &format!("HIT_CONFIRMED | id=mirimanoff-prime | pts=50 | p={p}"))?;
        }
        count += 1;
        if count % 500_000 == 0 { log(path, &format!("GP_PROGRESS | task=wieferich_mirimanoff | p={p}"))?; }
    }
    Ok(())
}

fn fermat_factors(path: &Path, max_m: u32, max_k: u64) -> io::Result<()> {
    for m in 14..=max_m {
        let Some(exp) = 1u64.checked_shl(m) else { break; };
        let Some(step) = m.checked_add(2).and_then(|s| 1u64.checked_shl(s)) else { break; };
        for k in 1..=max_k {
            let Some(p) = k.checked_mul(step).and_then(|v| v.checked_add(1)) else { break; };
            if is_prime(p) && pow_mod(2, exp, p) == p - 1 {
                log(path, &format!("GP_INFO | fermat_factor | m={m} | p={p}"))?;
            }
        }
        log(path, &format!("GP_PROGRESS | task=fermat_factors | m={m}"))?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut path = PathBuf::from("runs/pari_z3.log");
    let mut once = false;
    let mut limits = Limits { brocard_max: 50_000, prime_max: 200_000_000, fermat_max_m: 30, fermat_max_k: 500_000 };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--once" => once = true,
            "--brocard-max" => limits.brocard_max = args.next().ok_or("missing --brocard-max")?.parse()?,
            "--prime-max" => limits.prime_max = args.next().ok_or("missing --prime-max")?.parse()?,
            "--fermat-max-m" => limits.fermat_max_m = args.next().ok_or("missing --fermat-max-m")?.parse()?,
            "--fermat-max-k" => limits.fermat_max_k = args.next().ok_or("missing --fermat-max-k")?.parse()?,
            "--help" | "-h" => {
                println!("pari-z3-hunter [LOG] [--once] [--brocard-max 50000] [--prime-max 200000000] [--fermat-max-m 30] [--fermat-max-k 500000]");
                return Ok(());
            }
            s if s.starts_with('-') => return Err(format!("unknown option: {s}").into()),
            _ => path = PathBuf::from(arg),
        }
    }
    if !(8..=50_000).contains(&limits.brocard_max)
        || !(3_512..=200_000_000).contains(&limits.prime_max)
        || !(14..=30).contains(&limits.fermat_max_m)
        || !(1..=500_000).contains(&limits.fermat_max_k) {
        return Err("bounds must remain within n=8..50000, p=3512..200000000, m=14..30, k=1..500000".into());
    }
    parent_dir(&path)?;
    log(&path, &format!("PARI_Z3_HUNTER_START | ts={} | engine=rust", timestamp()))?;
    loop {
        for name in ["brocard-ramanujan-sweep", "wieferich-wall-sun-sun", "fermat-factor-and-oeis"] {
            log(&path, &format!("GP_TASK_START | ts={} | task={name}", timestamp()))?;
            match name {
                "brocard-ramanujan-sweep" => brocard(&path, limits.brocard_max)?,
                "wieferich-wall-sun-sun" => wieferich_mirimanoff(&path, limits.prime_max)?,
                _ => fermat_factors(&path, limits.fermat_max_m, limits.fermat_max_k)?,
            }
            log(&path, &format!("GP_TASK_DONE | ts={} | task={name}", timestamp()))?;
        }
        if once { return Ok(()); }
        thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_log(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pari-z3-hunter-{}-{tag}.log", std::process::id()))
    }

    fn trial_is_prime(n: u64) -> bool {
        if n < 2 {
            return false;
        }
        if n == 2 || n == 3 {
            return true;
        }
        if n.is_multiple_of(2) || n.is_multiple_of(3) {
            return false;
        }
        let mut d = 5u64;
        while d <= n / d {
            if n.is_multiple_of(d) || n.is_multiple_of(d + 2) {
                return false;
            }
            d += 6;
        }
        true
    }

    #[test]
    fn pow_mod_handles_boundary_moduli_and_large_values() {
        assert_eq!(pow_mod(0, 0, 0), 0);
        assert_eq!(pow_mod(5, 3, 0), 0);
        assert_eq!(pow_mod(0, 0, 1), 0);
        assert_eq!(pow_mod(123, 456, 1), 0);
        assert_eq!(pow_mod(0, 0, 2), 1);
        assert_eq!(pow_mod(0, 5, 7), 0);
        assert_eq!(pow_mod(2, 10, 1000), 24);
        // Fermat's little theorem at largest 64-bit prime (2^64 - 59).
        let largest_u64_prime = u64::MAX - 58;
        assert_eq!(pow_mod(2, largest_u64_prime - 1, largest_u64_prime), 1);
        assert_eq!(pow_mod(u64::MAX, u64::MAX, largest_u64_prime), pow_mod(58, u64::MAX, largest_u64_prime));
    }

    #[test]
    fn is_prime_handles_boundaries_carmichael_and_strong_pseudoprimes() {
        assert!(!is_prime(0));
        assert!(!is_prime(1));
        assert!(is_prime(2));
        assert!(is_prime(3));
        assert!(!is_prime(4));

        // Exhaustive check up to 20_000.
        for n in 0..=20_000u64 {
            assert_eq!(is_prime(n), trial_is_prime(n), "mismatch at n={n}");
        }

        // Carmichael numbers and strong pseudoprimes must be rejected.
        for composite in [
            561u64,
            1_105,
            1_729,
            2_047,
            2_465,
            2_821,
            6_601,
            8_911,
            1_373_653,
            25_326_001,
            3_215_031_751,
            4_759_123_141,
            341_550_071_728_321,
            u64::MAX,
            u64::MAX - 2,
        ] {
            assert!(!is_prime(composite), "composite {composite} flagged prime");
        }

        // Notable large primes including Fermat/Mersenne primes and largest u64 prime.
        for p in [
            641u64,
            65_537,
            6_700_417,
            1_214_251_009,
            4_294_967_291,
            (1u64 << 61) - 1,
            u64::MAX - 58,
        ] {
            assert!(is_prime(p), "prime {p} flagged composite");
        }
    }

    #[test]
    fn randomized_is_prime_and_pow_mod_invariants() {
        let mut rng = 0x9A81_2323_F00D_1337u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..400 {
            let n = next() % 10_000_000_000;
            assert_eq!(is_prime(n), trial_is_prime(n), "random primality mismatch at {n}");
        }

        for _ in 0..300 {
            let m = 2 + (next() % 1_000_000_000);
            let a = next();
            let e1 = next() % 100_000;
            let e2 = next() % 100_000;
            let lhs = pow_mod(a, e1 + e2, m);
            let rhs = ((pow_mod(a, e1, m) as u128 * pow_mod(a, e2, m) as u128) % m as u128) as u64;
            assert_eq!(lhs, rhs, "a={a} e1={e1} e2={e2} m={m}");
        }
    }

    #[test]
    fn bounded_searches_handle_empty_overflow_and_known_fermat_factor() {
        let log_path = temp_log("searches");
        let _ = fs::remove_file(&log_path);

        // Empty ranges return cleanly without creating errors.
        brocard(&log_path, 0).unwrap();
        brocard(&log_path, 7).unwrap();
        brocard(&log_path, 20).unwrap();

        wieferich_mirimanoff(&log_path, 0).unwrap();
        wieferich_mirimanoff(&log_path, 100).unwrap();
        wieferich_mirimanoff(&log_path, 5_000).unwrap();

        // Empty and shift-boundary Fermat searches must not panic.
        fermat_factors(&log_path, 0, 0).unwrap();
        fermat_factors(&log_path, 13, 10).unwrap();
        fermat_factors(&log_path, 65, 0).unwrap();

        // Known prime factor of F_15 = 2^(2^15) + 1 is 1214251009 = 9264 * 2^17 + 1.
        fermat_factors(&log_path, 15, 9_264).unwrap();
        let text = fs::read_to_string(&log_path).unwrap();
        let _ = fs::remove_file(&log_path);
        assert!(
            text.contains("GP_INFO | fermat_factor | m=15 | p=1214251009"),
            "expected known F_15 factor in log, got:\n{text}"
        );
    }
}
