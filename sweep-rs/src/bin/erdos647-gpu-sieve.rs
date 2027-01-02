//! Port of the CPU divisor sieve actually used by the Python program.
//! The legacy GPU name is preserved, but no GPU backend was called by its main.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::{error::Error, time::Instant};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn next_wheel_value(n: usize, stride: usize, limit: usize) -> Option<usize> {
    n.checked_add(stride).filter(|&next| next <= limit)
}

/// Merge the two ascending progressions, keeping only the requested prefix.
/// Continue counting after the prefix fills so the reported total stays exact.
fn wheel(limit: usize, primorial: usize, retain: usize) -> Result<(Vec<usize>, usize)> {
    if primorial == 0 { return Err("wheel stride must be positive".into()); }
    let mut a = (24 / primorial + 1).checked_mul(primorial).filter(|&n| n <= limit);
    let mut b = Some(360_360 * 3).filter(|&n| n <= limit);
    let mut prefix = Vec::new();
    let mut total = 0;
    while let Some(n) = match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(n), None) | (None, Some(n)) => Some(n),
        (None, None) => None,
    } {
        if prefix.len() < retain {
            prefix.try_reserve(1)?;
            prefix.push(n);
        }
        total += 1;
        // Advance both streams on equality to count overlapping candidates once.
        if a == Some(n) { a = next_wheel_value(n, primorial, limit); }
        if b == Some(n) { b = next_wheel_value(n, 360_360 * 8, limit); }
    }
    Ok((prefix, total))
}

fn divisor_counts(max: usize) -> Result<Vec<u32>> {
    let len = max.checked_add(1).ok_or("divisor table length overflow")?;
    let mut tau = Vec::new();
    tau.try_reserve_exact(len)?;
    // Every n > 1 has divisors 1 and n. Enumerate only the smaller
    // member d of each remaining pair (d, n/d), beginning at d².
    tau.resize(len, 2u32);
    tau[0] = 0;
    if max >= 1 { tau[1] = 1; }
    let mut d = 2;
    // Division avoids overflow in the loop bound; the square is safe inside.
    while d <= max / d {
        let square = d * d;
        for multiple in (square..=max).step_by(d) { tau[multiple] += 2; }
        // A perfect-square pair contributes its equal divisor only once.
        tau[square] -= 1;
        d += 1;
    }
    Ok(tau)
}

fn main() -> Result<()> {
    let mut max_n = 10_000_000usize;
    let mut wheel_limit = 100_000_000usize;
    let mut wheel_count = 1_000usize;
    let mut primorial = 720_720usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("erdos647-gpu-sieve [--max-n 10000000] [--wheel-limit 100000000] [--wheel-count 1000] [--primorial 720720]");
            return Ok(());
        }
        let value = args.next().ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--max-n" => max_n = value.parse()?, "--wheel-limit" => wheel_limit = value.parse()?,
            "--wheel-count" => wheel_count = value.parse()?, "--primorial" => primorial = value.parse()?,
            _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    if !(1..=10_000_000).contains(&max_n) || wheel_limit > 100_000_000 || wheel_count > 1_000 || primorial == 0 {
        return Err("require max-n=1..10000000, wheel-limit<=100000000, wheel-count<=1000, primorial>0".into());
    }
    let (checked_wheel, generated_wheel_count) = wheel(wheel_limit, primorial, wheel_count)?;
    // A wheel candidate needs every tau(m) with m<n, including those beyond max_n.
    let sieve_max = max_n.max(checked_wheel.last().copied().unwrap_or(1).saturating_sub(1));
    println!("Erdos647 divisor sieve (CPU backend)");
    println!("Contiguous search through {max_n}; {} selected wheel candidates through {wheel_limit}", checked_wheel.len());
    println!("Computing tau through {sieve_max}; storage about {:.1} MiB", (sieve_max + 1) as f64 * 4.0 / 1_048_576.0);
    let start = Instant::now();
    let tau = divisor_counts(sieve_max)?;
    println!("Divisor sieve completed in {:.1}s", start.elapsed().as_secs_f64());
    let mut running_max = 0u64;
    let mut candidates = Vec::new();
    let mut witnesses = Vec::new();
    let mut wheel_index = 0;
    let mut record_gaps = Vec::new();
    let mut maximum_gap = 0;
    let mut maximum_gap_n = 0;
    let mut final_gap = 0;
    // Evaluate n before incorporating tau(n): running_max is over m<n.
    for n in 1..=sieve_max + 1 {
        if n >= 25 && n <= max_n && running_max <= n as u64 + 2 {
            candidates.push((n, running_max, n as u64 + 2));
        }
        if checked_wheel.get(wheel_index) == Some(&n) {
            if running_max <= n as u64 + 2 { witnesses.push((n, running_max)); }
            wheel_index += 1;
        }
        if let Some(&tau_n) = tau.get(n) {
            running_max = running_max.max(n as u64 + tau_n as u64);
            if n <= max_n {
                let gap = running_max - n as u64;
                if record_gaps.is_empty() || gap > maximum_gap {
                    maximum_gap = gap;
                    maximum_gap_n = n;
                    record_gaps.push((n, gap));
                }
                if n == max_n { final_gap = gap; }
            }
        }
    }
    println!("Contiguous candidates: {}", candidates.len());
    for &(n, maximum, bound) in candidates.iter().take(10) { println!("n={n}: max={maximum}, bound={bound}"); }
    println!("Wheel candidates tested: {} of {} generated", checked_wheel.len(), generated_wheel_count);
    for &(n, maximum) in &witnesses { println!("NUMERICAL_WITNESS | n={n} | max={maximum}"); }
    if witnesses.is_empty() { println!("No witnesses in wheel candidates tested"); }
    println!("Gap at n={max_n}: {final_gap}");
    println!("Maximum gap: {maximum_gap} at n={maximum_gap_n}");
    println!("Number of gap records: {}", record_gaps.len());
    for &(n, gap) in &record_gaps[record_gaps.len().saturating_sub(10)..] { println!("n={n}: gap={gap}"); }
    println!("Numerical results only; no formal proof or submission is produced.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn wheel_reference(limit: usize, primorial: usize) -> Vec<usize> {
        let mut candidates = BTreeSet::new();
        for t in 1..=limit / primorial {
            let n = primorial * t;
            if n > 24 { candidates.insert(n); }
        }
        for u in 0..=limit / (360_360 * 8) {
            let n = 360_360 * (8 * u + 3);
            if n > 24 && n <= limit { candidates.insert(n); }
        }
        candidates.into_iter().collect()
    }

    #[test]
    fn wheel_prefix_and_total_match_tree_reference() {
        let mut cases = vec![(0, 1), (24, 1), (25, 1), (100, usize::MAX)];
        for limit in [26, 100, 1_000, 10_000] {
            for stride in [1, 2, 7, 24, 25, 26, 101] { cases.push((limit, stride)); }
        }
        for limit in [1_081_079, 1_081_080, 2_162_160, 3_963_960, 100_000_000] {
            for stride in [360_360, 720_720, 1_081_080, usize::MAX] { cases.push((limit, stride)); }
        }
        for (limit, stride) in cases {
            let expected = wheel_reference(limit, stride);
            for retain in [0, 1, 3, 1_000] {
                let (prefix, total) = wheel(limit, stride, retain).unwrap();
                assert_eq!(prefix, expected[..retain.min(expected.len())], "limit={limit}, stride={stride}, retain={retain}");
                assert_eq!(total, expected.len());
                assert!(prefix.len() <= retain);
            }
        }
    }

    #[test]
    fn wheel_rejects_zero_stride_and_stops_before_overflow() {
        assert!(wheel(0, 0, 0).is_err());
        assert!(wheel(100, 0, 10).is_err());
        assert_eq!(next_wheel_value(usize::MAX - 1, 2, usize::MAX), None);
        assert_eq!(next_wheel_value(24, 1, 25), Some(25));
        assert_eq!(next_wheel_value(25, 1, 25), None);
    }

    fn reference(max: usize) -> Vec<u32> {
        let mut counts = vec![0; max + 1];
        for d in 1..=max {
            for n in (d..=max).step_by(d) { counts[n] += 1; }
        }
        counts
    }

    #[test]
    fn matches_full_divisor_enumeration() {
        for max in [0, 1, 2, 3, 4, 8, 9, 15, 16, 24, 25, 63, 64, 100, 101, 10_000, 100_000] {
            assert_eq!(divisor_counts(max).unwrap(), reference(max), "max={max}");
        }
    }

    #[test]
    fn square_divisors_are_not_double_counted() {
        let counts = divisor_counts(10_000).unwrap();
        for (n, &count) in counts.iter().enumerate().skip(1) {
            let root = (n as f64).sqrt() as usize;
            assert_eq!(count % 2 == 1, root * root == n, "n={n}");
        }
    }

    #[test]
    fn rejects_overflowing_table_length() {
        assert!(divisor_counts(usize::MAX).is_err());
    }

    #[test]
    fn next_wheel_value_boundary_and_overflow_cases() {
        assert_eq!(next_wheel_value(0, 0, 0), Some(0));
        assert_eq!(next_wheel_value(0, 1, 0), None);
        assert_eq!(next_wheel_value(usize::MAX, 0, usize::MAX), Some(usize::MAX));
        assert_eq!(next_wheel_value(usize::MAX, 1, usize::MAX), None);
        assert_eq!(next_wheel_value(1, usize::MAX, usize::MAX), None);
        assert_eq!(next_wheel_value(0, usize::MAX, usize::MAX), Some(usize::MAX));
        assert_eq!(next_wheel_value(usize::MAX - 5, 5, usize::MAX), Some(usize::MAX));
        assert_eq!(next_wheel_value(usize::MAX - 5, 6, usize::MAX), None);
    }

    #[test]
    fn wheel_huge_retain_and_overlapping_progressions() {
        // Huge `retain` must not preallocate `usize::MAX` elements.
        let (prefix, total) = wheel(100, 10, usize::MAX).unwrap();
        assert_eq!(prefix, vec![30, 40, 50, 60, 70, 80, 90, 100]);
        assert_eq!(total, 8);

        // Stride dividing 360_360 * 3 causes exact overlaps with the second progression.
        let limit = 360_360 * 11;
        for stride in [360_360, 1_081_080, 120_120] {
            let expected = wheel_reference(limit, stride);
            let (prefix, total) = wheel(limit, stride, expected.len() + 5).unwrap();
            assert_eq!(prefix, expected);
            assert_eq!(total, expected.len());
            assert!(prefix.windows(2).all(|w| w[0] < w[1]));
        }
    }

    #[test]
    fn randomized_wheel_and_divisor_invariants() {
        let mut rng = 0x6470_9876_5432_10EFu64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        // Randomized wheel equivalence against BTreeSet reference.
        for _ in 0..80 {
            let limit = (next() % 5_000_000) as usize;
            let stride = match next() % 5 {
                0 => 1 + (next() % 500) as usize,
                1 => 360_360 * (1 + (next() % 4) as usize),
                2 => 24 + (next() % 10) as usize,
                3 => usize::MAX,
                _ => 1 + (next() % 50_000) as usize,
            };
            // Avoid slow enumeration when limit is large and stride is tiny.
            let limit = if stride < 100 { limit % 5_000 } else { limit };
            let retain = (next() % 32) as usize;
            let expected = wheel_reference(limit, stride);
            let (prefix, total) = wheel(limit, stride, retain).unwrap();
            assert_eq!(prefix, expected[..retain.min(expected.len())]);
            assert_eq!(total, expected.len());
        }

        // Divisor count multiplicativity and prime-power invariants.
        let max = 20_000usize;
        let tau = divisor_counts(max).unwrap();
        assert_eq!(tau[0], 0);
        assert_eq!(tau[1], 1);

        let gcd = |mut a: usize, mut b: usize| {
            while b != 0 {
                let t = a % b;
                a = b;
                b = t;
            }
            a
        };

        // Prime powers: tau(p^k) == k + 1.
        for p in [2usize, 3, 5, 7, 11, 13] {
            let mut val = p;
            let mut k = 1u32;
            while val <= max {
                assert_eq!(tau[val], k + 1, "p={p} k={k}");
                val = val.saturating_mul(p);
                k += 1;
            }
        }

        // Random coprime pairs: tau(a * b) == tau(a) * tau(b).
        for _ in 0..200 {
            let a = 1 + (next() % 140) as usize;
            let b = 1 + (next() % 140) as usize;
            if a * b <= max && gcd(a, b) == 1 {
                assert_eq!(tau[a * b], tau[a] * tau[b], "a={a} b={b}");
            }
        }
    }
}
