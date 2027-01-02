//! Shared OEIS A085053 screening hot path and benchmark runner (`lts-worker bench`).
//!
//! Uses a fast 25-prime small-prime wheel prefilter in front of deterministic
//! 7-base Miller-Rabin backed by `lafto_protocol::math::{mul_mod64, pow_mod64}`.
use lafto_protocol::math::{a085053_is_candidate, mul_mod64, pow_mod64};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{thread, time::Instant};

/// First 25 primes (2..=97), matching `lafto_protocol::math`.
#[allow(dead_code)]
pub const SMALL_PRIMES_25: [u64; 25] = [
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
];

/// Deterministic Miller-Rabin bases valid for all `u64`.
const MR_BASES_U64: [u64; 7] = [2, 325, 9_375, 28_178, 450_775, 9_780_504, 1_795_265_022];

/// Fast 25-prime wheel prefilter for integers `n > 97`.
///
/// Layer 1 checks the mod-210 wheel (`2, 3, 5, 7`), eliminating ~77.1% of integers
/// immediately; layer 2 checks the remaining 21 small primes (`11..=97`) with
/// compile-time constant divisors (lowered by LLVM to reciprocal multiplies),
/// filtering ~88.0% of all integers before Miller-Rabin.
#[inline(always)]
fn has_small_prime_factor_25_gt_97(n: u64) -> bool {
    // Mod-210 wheel: 2 * 3 * 5 * 7
    if (n & 1) == 0 || n.is_multiple_of(3) || n.is_multiple_of(5) || n.is_multiple_of(7) {
        return true;
    }
    // Remaining 21 primes through 97 (all compile-time constants -> fast magic multiplies).
    n.is_multiple_of(11)
        || n.is_multiple_of(13)
        || n.is_multiple_of(17)
        || n.is_multiple_of(19)
        || n.is_multiple_of(23)
        || n.is_multiple_of(29)
        || n.is_multiple_of(31)
        || n.is_multiple_of(37)
        || n.is_multiple_of(41)
        || n.is_multiple_of(43)
        || n.is_multiple_of(47)
        || n.is_multiple_of(53)
        || n.is_multiple_of(59)
        || n.is_multiple_of(61)
        || n.is_multiple_of(67)
        || n.is_multiple_of(71)
        || n.is_multiple_of(73)
        || n.is_multiple_of(79)
        || n.is_multiple_of(83)
        || n.is_multiple_of(89)
        || n.is_multiple_of(97)
}

#[inline]
fn is_prime_miller_rabin(n: u64) -> bool {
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

/// Deterministic `u64` primality test using the 25-prime wheel prefilter
/// and `lafto_protocol::math` modular arithmetic.
#[allow(dead_code)]
#[inline]
pub fn is_prime_fast(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    if n <= 97 {
        return SMALL_PRIMES_25.contains(&n);
    }
    if has_small_prime_factor_25_gt_97(n) {
        return false;
    }
    if n < 101 * 101 {
        return true;
    }
    is_prime_miller_rabin(n)
}

/// Returns `true` if `n` survives the OEIS A085053 screen up to `k_limit`
/// (no `1 <= k <= min(n, k_limit)` yields a prime `n * k + 1`).
///
/// Exact parity with `lafto_protocol::math::a085053_is_candidate(n, k_limit)`
/// across all `u64` values including edge cases and overflow bounds.
pub fn screen_k(n: u64, k_limit: u64) -> bool {
    if n <= 1 || k_limit == 0 {
        return false;
    }
    let cap = n.min(k_limit);
    if n.checked_mul(cap).and_then(|p| p.checked_add(1)).is_none() {
        return false;
    }
    if n < 97 {
        return a085053_is_candidate(n, k_limit);
    }
    // For odd n >= 2, odd k makes n*k + 1 >= 4 even (never prime), so step by 2.
    let step = if n & 1 == 1 { 2 } else { 1 };
    if step > cap {
        return true;
    }
    let delta = n * step;
    let mut k = step;
    let mut cand = delta + 1;
    loop {
        if !has_small_prime_factor_25_gt_97(cand)
            && (cand < 101 * 101 || is_prime_miller_rabin(cand))
        {
            return false;
        }
        if cap - k < step {
            break;
        }
        k += step;
        cand += delta;
    }
    true
}

/// Default worker screen bound (`k <= min(n, 4096)`).
pub fn screen(n: u64) -> bool {
    screen_k(n, 4096)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchConfig {
    pub start: u64,
    pub count: u64,
    pub k_max: u64,
    pub threads: usize,
    pub json_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchReport {
    pub mode: String,
    pub threads: usize,
    pub start: u64,
    pub count: u64,
    pub k_max: u64,
    pub elapsed_ms: f64,
    pub ints_per_sec: f64,
    pub candidates: Vec<u64>,
}

/// Parse `lts-worker bench` arguments (`args[0]` = bin, `args[1]` = `"bench"`).
/// Supports positional `[start] [count] [k_max]` and optional flags:
/// `--json`, `--start <N>`, `--count <N>`, `--k-max <N>`, `--threads <N>`.
pub fn parse_args(args: &[String], default_threads: usize) -> Result<BenchConfig, String> {
    let mut start: Option<u64> = None;
    let mut count: Option<u64> = None;
    let mut k_max: Option<u64> = None;
    let mut threads: usize = default_threads.clamp(1, 256);
    let mut json_mode = false;
    let mut positionals: Vec<u64> = Vec::new();

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--start" => {
                let val = args.get(i + 1).ok_or("--start requires a value")?;
                start = Some(val.parse().map_err(|_| format!("invalid --start: {val}"))?);
                i += 2;
            }
            "--count" => {
                let val = args.get(i + 1).ok_or("--count requires a value")?;
                count = Some(val.parse().map_err(|_| format!("invalid --count: {val}"))?);
                i += 2;
            }
            "--k-max" | "--k_max" | "--k-limit" => {
                let val = args.get(i + 1).ok_or("--k-max requires a value")?;
                k_max = Some(val.parse().map_err(|_| format!("invalid --k-max: {val}"))?);
                i += 2;
            }
            "--threads" => {
                let val = args.get(i + 1).ok_or("--threads requires a value")?;
                let parsed: usize = val
                    .parse()
                    .map_err(|_| format!("invalid --threads: {val}"))?;
                threads = parsed.clamp(1, 256);
                i += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown bench flag: {flag}"));
            }
            raw => {
                let parsed: u64 = raw
                    .parse()
                    .map_err(|_| format!("invalid bench positional argument: {raw}"))?;
                positionals.push(parsed);
                i += 1;
            }
        }
    }

    Ok(BenchConfig {
        start: start
            .or_else(|| positionals.first().copied())
            .unwrap_or(60_000_000_000),
        count: count
            .or_else(|| positionals.get(1).copied())
            .unwrap_or(100_000),
        k_max: k_max
            .or_else(|| positionals.get(2).copied())
            .unwrap_or(512),
        threads,
        json_mode,
    })
}

fn screen_range_mt(start: u64, count: u64, k_max: u64, threads: usize) -> Vec<u64> {
    if count == 0 {
        return Vec::new();
    }
    let end = start.saturating_add(count);
    let actual_count = end.saturating_sub(start);
    let threads = threads.clamp(1, 256);
    if threads == 1 || actual_count < 64 {
        let mut cands = Vec::new();
        for n in start..end {
            if screen_k(n, k_max) {
                cands.push(n);
            }
        }
        return cands;
    }
    let chunk = actual_count.div_ceil(threads as u64);
    let mut cands = Vec::new();
    thread::scope(|sc| {
        let mut handles = Vec::new();
        for tid in 0..threads {
            let lo = start.saturating_add((tid as u64).saturating_mul(chunk));
            if lo >= end {
                break;
            }
            let hi = lo.saturating_add(chunk).min(end);
            handles.push(sc.spawn(move || {
                let mut local = Vec::new();
                for n in lo..hi {
                    if screen_k(n, k_max) {
                        local.push(n);
                    }
                }
                local
            }));
        }
        for h in handles {
            match h.join() {
                Ok(local) => cands.extend(local),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
    });
    cands.sort_unstable();
    cands
}

/// Run the shared A085053 benchmark and return a structured `BenchReport`.
pub fn run_bench(cfg: &BenchConfig) -> BenchReport {
    let started = Instant::now();
    let candidates = screen_range_mt(cfg.start, cfg.count, cfg.k_max, cfg.threads);
    let elapsed_secs = started.elapsed().as_secs_f64();
    BenchReport {
        mode: "a085053_cpu".to_string(),
        threads: cfg.threads,
        start: cfg.start,
        count: cfg.count,
        k_max: cfg.k_max,
        elapsed_ms: elapsed_secs * 1000.0,
        ints_per_sec: cfg.count as f64 / elapsed_secs.max(1e-9),
        candidates,
    }
}

/// Format a `BenchReport` as structured JSON containing
/// `{mode, threads, start, count, k_max, elapsed_ms, ints_per_sec, candidates}`.
pub fn format_json(report: &BenchReport) -> Result<String, serde_json::Error> {
    serde_json::to_string(report)
}

/// Entrypoint for `lts-worker bench`.
pub fn run(args: &[String], default_threads: usize) -> Result<(), Box<dyn std::error::Error>> {
    let cfg = parse_args(args, default_threads)?;
    if cfg.json_mode {
        let report = run_bench(&cfg);
        println!("{}", format_json(&report)?);
        return Ok(());
    }

    let t1 = Instant::now();
    let cands_1t = screen_range_mt(cfg.start, cfg.count, cfg.k_max, 1);
    let s1 = t1.elapsed().as_secs_f64();

    let tmt = Instant::now();
    let cands_mt = screen_range_mt(cfg.start, cfg.count, cfg.k_max, cfg.threads);
    let smt = tmt.elapsed().as_secs_f64();

    assert_eq!(cands_1t, cands_mt, "1t and mt screening candidates must match");
    let out = json!({
        "event": "cpu_screen_bench",
        "start": cfg.start,
        "count": cfg.count,
        "k_limit": cfg.k_max,
        "threads": cfg.threads,
        "candidates": cands_1t,
        "single_thread_seconds": s1,
        "single_thread_rate_per_sec": cfg.count as f64 / s1.max(1e-9),
        "multi_thread_seconds": smt,
        "multi_thread_rate_per_sec": cfg.count as f64 / smt.max(1e-9),
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lafto_protocol::math::{a085053_is_candidate, is_prime_u64};

    #[test]
    fn is_prime_fast_matches_protocol_across_boundaries() {
        for n in 0..=12_000u64 {
            assert_eq!(is_prime_fast(n), is_prime_u64(n), "mismatch at n={n}");
        }
        let special = [
            97,
            98,
            101,
            101 * 101 - 1,
            101 * 101,
            101 * 101 + 1,
            561,                   // Carmichael
            1_105,                 // Carmichael
            1_729,                 // Carmichael
            341_550_071_728_321,   // strong pseudoprime to first 7 primes
            60_000_000_001,
            18_446_744_073_709_551_557, // largest u64 prime
            u64::MAX,
        ];
        for n in special {
            assert_eq!(is_prime_fast(n), is_prime_u64(n), "mismatch at special n={n}");
        }
    }

    #[test]
    fn a085053_screen_k_matches_lafto_protocol_math() {
        // Exhaustive small range including n=0, n=1, small-prime crossings, and k_max=0.
        for k_max in [0u64, 1, 2, 16, 128, 512] {
            for n in 0..=500u64 {
                assert_eq!(
                    screen_k(n, k_max),
                    a085053_is_candidate(n, k_max),
                    "parity mismatch at n={n}, k_max={k_max}"
                );
            }
        }
        // Large 64-bit production search band.
        for n in 60_000_000_000u64..60_000_000_400 {
            assert_eq!(
                screen_k(n, 512),
                a085053_is_candidate(n, 512),
                "large-n parity mismatch at n={n}"
            );
        }
        // Overflow boundary checks.
        for n in [u64::MAX / 2, u64::MAX / 2 + 1, u64::MAX - 1, u64::MAX] {
            assert_eq!(
                screen_k(n, 16),
                a085053_is_candidate(n, 16),
                "overflow parity mismatch at n={n}"
            );
        }
    }

    #[test]
    fn bench_json_mode_emits_structured_schema() {
        let args: Vec<String> = [
            "lts-worker",
            "bench",
            "--json",
            "--start",
            "1000",
            "--count",
            "500",
            "--k-max",
            "64",
            "--threads",
            "2",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cfg = parse_args(&args, 4).unwrap();
        assert!(cfg.json_mode);
        assert_eq!(cfg.start, 1000);
        assert_eq!(cfg.count, 500);
        assert_eq!(cfg.k_max, 64);
        assert_eq!(cfg.threads, 2);

        let report = run_bench(&cfg);
        let serialized = format_json(&report).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();

        let obj = parsed.as_object().expect("JSON output must be an object");
        for key in [
            "mode",
            "threads",
            "start",
            "count",
            "k_max",
            "elapsed_ms",
            "ints_per_sec",
            "candidates",
        ] {
            assert!(obj.contains_key(key), "missing required JSON key: {key}");
        }
        assert_eq!(obj.len(), 8, "unexpected extra keys in --json schema");
        assert_eq!(parsed["mode"], "a085053_cpu");
        assert_eq!(parsed["threads"], 2);
        assert_eq!(parsed["start"], 1000);
        assert_eq!(parsed["count"], 500);
        assert_eq!(parsed["k_max"], 64);
        assert!(parsed["elapsed_ms"].as_f64().unwrap() >= 0.0);
        assert!(parsed["ints_per_sec"].as_f64().unwrap() > 0.0);

        let roundtrip: BenchReport = serde_json::from_str(&serialized).unwrap();
        let expected_cands: Vec<u64> = (1000..1500)
            .filter(|&n| a085053_is_candidate(n, 64))
            .collect();
        assert_eq!(roundtrip.candidates, expected_cands);
    }

    #[test]
    fn bench_arg_parser_supports_positional_and_rejects_bad_flags() {
        let pos: Vec<String> = ["lts-worker", "bench", "5000", "250", "128", "--json"]
            .into_iter()
            .map(String::from)
            .collect();
        let cfg = parse_args(&pos, 8).unwrap();
        assert_eq!(
            cfg,
            BenchConfig {
                start: 5000,
                count: 250,
                k_max: 128,
                threads: 8,
                json_mode: true,
            }
        );

        let bad: Vec<String> = ["lts-worker", "bench", "--bogus"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_args(&bad, 4).is_err());
    }
}
