//! Pure Rust port of the three bounded elementary arithmetic searches.
//! Binary and GP_* log names are retained for compatibility.
use lafto_sweep::{log, parent_dir, timestamp};
use num_bigint::BigUint;
use std::{error::Error, io, path::{Path, PathBuf}, thread, time::Duration};

struct Limits { brocard_max: u32, prime_max: u64, fermat_max_m: u32, fermat_max_k: u64 }

fn pow_mod(mut base: u64, mut exponent: u64, modulus: u64) -> u64 {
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
        if n % p == 0 { return n == p; }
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
        let modulus = p * p;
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
        let step = 1u64 << (m + 2);
        for k in 1..=max_k {
            let p = k * step + 1;
            if is_prime(p) && pow_mod(2, 1u64 << m, p) == p - 1 {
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
