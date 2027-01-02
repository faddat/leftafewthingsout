//! 0-token CPU counterexample hunter (exact 128-bit arithmetic).
//!
//! Targets the same disjoint 50B+ lanes as `mobile/src/engines/cpuHunter.ts`:
//!   * `oeis-a000215` (40 pts): non-Fermat odd n > 5 with ((n-1)^4 - 1) | (2^(n-1) - 1)
//!   * `oeis-a085053` (32 pts): n >= 2 with no 1 <= k <= n making n*k + 1 prime
//!
//! Why u128 + Montgomery: for k = n-1 ~ 5e10 the modulus k^2 ± 1 is ~2^71, so a 64-bit
//! `k * k` silently overflows (the C++/Metal/GLES hunters compute a *wrong* modulus above
//! 2^32) and a 128-bit product overflows u128. We use a 3×32-bit-limb Montgomery multiplier
//! (modulus < 2^96, odd) which is both exact and ~5× faster than shift-add.
//!
//! A085053 membership needs *every* k <= n checked, which is infeasible above ~1e8. Every
//! engine in this repo sieves with k <= 512 ([`A085053_SIEVE_K`]); we keep that fast path and
//! additionally confirm survivors on the CPU up to [`A085053_CONFIRM_K`] before reporting,
//! recording the bound that was actually verified in the witness.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const A000215_POINTS: u32 = 40;
pub const A085053_POINTS: u32 = 32;
/// Sieve bound shared with the Metal / GLES / OpenMP kernels.
pub const A085053_SIEVE_K: u64 = 512;
/// CPU confirmation bound beyond the sieve before a candidate is reported as a hit.
pub const A085053_CONFIRM_K: u64 = 4096;
/// Above this n the A000215 GPU kernel (u64 `k*k`) is wrong; CPU only.
#[cfg_attr(not(feature = "gpu"), allow(dead_code))]
pub const GPU_A000215_MAX_N: u64 = u32::MAX as u64;

// ───────────────────────────── reference arithmetic ─────────────────────────────

/// Exact (a * b) % m for any u128 modulus via shift-add. Slow; used as the oracle in tests
/// and for moduli Montgomery cannot handle (even or >= 2^96).
pub fn mul_mod_ref(mut a: u128, mut b: u128, m: u128) -> u128 {
    assert!(m > 0);
    if a >= m {
        a %= m;
    }
    if b >= m {
        b %= m;
    }
    let mut res: u128 = 0;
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

/// (base ^ exp) % m by square-and-multiply using [`mul_mod_ref`].
pub fn pow_mod_ref(base: u128, mut exp: u64, m: u128) -> u128 {
    let mut r = 1 % m;
    let mut a = base % m;
    while exp > 0 {
        if exp & 1 == 1 {
            r = mul_mod_ref(r, a, m);
        }
        a = mul_mod_ref(a, a, m);
        exp >>= 1;
    }
    r
}

/// Montgomery multiplier for an odd modulus `n` with 3 < n < 2^96 (R = 2^96, CIOS).
#[derive(Clone, Copy, Debug)]
pub struct Mont96 {
    n: [u32; 3],
    n_inv: u32,
    r2: [u32; 3],
}

const S: usize = 3;

fn limbs(x: u128) -> [u32; S] {
    [(x & 0xffff_ffff) as u32, ((x >> 32) & 0xffff_ffff) as u32, ((x >> 64) & 0xffff_ffff) as u32]
}

fn from_limbs(l: [u32; S]) -> u128 {
    (l[0] as u128) | ((l[1] as u128) << 32) | ((l[2] as u128) << 64)
}

fn ge(a: [u32; S], b: [u32; S]) -> bool {
    from_limbs(a) >= from_limbs(b)
}

fn sub(a: [u32; S], b: [u32; S]) -> [u32; S] {
    limbs(from_limbs(a).wrapping_sub(from_limbs(b)))
}

impl Mont96 {
    pub fn new(n: u128) -> Option<Self> {
        if n < 3 || n >= (1u128 << 96) || n & 1 == 0 {
            return None;
        }
        // -n^-1 mod 2^32 by Newton iteration: x <- x * (2 - n * x)
        let n0 = n as u32;
        let mut inv: u32 = 1;
        for _ in 0..5 {
            inv = inv.wrapping_mul(2u32.wrapping_sub(n0.wrapping_mul(inv)));
        }
        let r = (1u128 << 96) % n;
        let r2 = mul_mod_ref(r, r, n);
        Some(Self { n: limbs(n), n_inv: inv.wrapping_neg(), r2: limbs(r2) })
    }

    /// x * R mod n  (x < n)
    pub fn to_mont(&self, x: u128) -> [u32; S] {
        self.mul(limbs(x), self.r2)
    }

    /// a * R^-1 mod n
    pub fn from_mont(&self, a: [u32; S]) -> u128 {
        from_limbs(self.mul(a, limbs(1)))
    }

    /// CIOS Montgomery multiplication: a * b * R^-1 mod n.
    pub fn mul(&self, a: [u32; S], b: [u32; S]) -> [u32; S] {
        let mut t = [0u32; S + 2];
        for i in 0..S {
            let mut carry: u128 = 0;
            for j in 0..S {
                let s = t[j] as u128 + (a[j] as u128) * (b[i] as u128) + carry;
                t[j] = s as u32;
                carry = s >> 32;
            }
            let s = t[S] as u128 + carry;
            t[S] = s as u32;
            t[S + 1] = (s >> 32) as u32;
            let m = t[0].wrapping_mul(self.n_inv);
            let s = t[0] as u128 + (m as u128) * (self.n[0] as u128);
            let mut carry = s >> 32;
            for j in 1..S {
                let s = t[j] as u128 + (m as u128) * (self.n[j] as u128) + carry;
                t[j - 1] = s as u32;
                carry = s >> 32;
            }
            let s = t[S] as u128 + carry;
            t[S - 1] = s as u32;
            t[S] = t[S + 1] + (s >> 32) as u32;
        }
        let mut r = [t[0], t[1], t[2]];
        if ge(r, self.n) {
            r = sub(r, self.n);
        }
        r
    }

    /// (base ^ exp) % n for an odd modulus < 2^96.
    pub fn pow(&self, base: u128, mut exp: u64) -> u128 {
        let mut a = self.to_mont(base);
        let mut r = self.to_mont(1);
        while exp > 0 {
            if exp & 1 == 1 {
                r = self.mul(r, a);
            }
            a = self.mul(a, a);
            exp >>= 1;
        }
        self.from_mont(r)
    }
}

/// (base ^ exp) % m, exact for any m > 0 (Montgomery when possible, reference otherwise).
pub fn pow_mod_u128(base: u128, exp: u64, m: u128) -> u128 {
    match Mont96::new(m) {
        Some(mont) => mont.pow(base % m, exp),
        None => pow_mod_ref(base, exp, m),
    }
}

// ───────────────────────────── predicates ─────────────────────────────

pub fn is_power_of_two(k: u128) -> bool {
    k > 0 && (k & (k - 1)) == 0
}

/// `oeis-a000215`: non-Fermat odd n > 5 with ((n-1)^4 - 1) | (2^(n-1) - 1).
///
/// k = n-1 is even, so d1 = k^2 - 1 and d2 = k^2 + 1 are coprime odd numbers and the
/// divisibility holds iff 2^k ≡ 1 modulo both — exactly the `checkA000215` predicate.
pub fn check_a000215(n: u128) -> bool {
    if n <= 5 || n & 1 == 0 {
        return false;
    }
    let k = n - 1;
    if is_power_of_two(k) {
        return false; // Fermat numbers 2^(2^j)+1
    }
    let Ok(k_exp) = u64::try_from(k) else {
        return false;
    };
    let k2 = k * k;
    let d2 = k2 + 1;
    if pow_mod_u128(2, k_exp, d2) != 1 {
        return false;
    }
    let d1 = k2 - 1;
    d1 > 0 && pow_mod_u128(2, k_exp, d1) == 1
}

const SMALL_PRIMES: [u64; 25] = [
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
];
/// Deterministic for every u64 (Jaeschke / Sorenson–Webster).
const MR_BASES: [u64; 7] = [2, 325, 9375, 28178, 450775, 9780504, 1795265022];

#[inline]
fn mul_mod_u64(a: u64, b: u64, m: u64) -> u64 {
    ((a as u128 * b as u128) % m as u128) as u64
}

fn pow_mod_u64(mut a: u64, mut e: u64, m: u64) -> u64 {
    let mut r = 1 % m;
    a %= m;
    while e > 0 {
        if e & 1 == 1 {
            r = mul_mod_u64(r, a, m);
        }
        a = mul_mod_u64(a, a, m);
        e >>= 1;
    }
    r
}

/// 25-prime wheel + deterministic 64-bit Miller-Rabin.
pub fn is_prime_u64(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    if n & 1 == 0 {
        return n == 2;
    }
    for &p in &SMALL_PRIMES[1..] {
        if n == p {
            return true;
        }
        if n % p == 0 {
            return false;
        }
    }
    let mut d = n - 1;
    let mut s = 0u32;
    while d & 1 == 0 {
        d >>= 1;
        s += 1;
    }
    for &base in &MR_BASES {
        let a = base % n;
        if a == 0 {
            continue;
        }
        let mut x = pow_mod_u64(a, d, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        let mut composite = true;
        for _ in 1..s {
            x = mul_mod_u64(x, x, n);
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

/// Smallest k in [1, k_max] with n*k + 1 prime, if any (n*k+1 must fit u64).
pub fn a085053_prime_witness(n: u64, k_max: u64) -> Option<u64> {
    witness_in_range(n, 1, k_max)
}

/// Result of the staged A085053 test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum A085053Verdict {
    /// n*k + 1 is prime for this k: n is not in the sequence.
    Witness(u64),
    /// No prime found up to `verified_k`: a candidate (the higher `verified_k`, the stronger).
    Candidate { verified_k: u64 },
}

/// Sieve (k <= 512) and, for survivors, confirm up to [`A085053_CONFIRM_K`] (or n, if smaller).
pub fn check_a085053(n: u64) -> A085053Verdict {
    if n < 2 {
        return A085053Verdict::Candidate { verified_k: 0 };
    }
    let max_k = n.min((u64::MAX - 1) / n);
    let verified_k = A085053_SIEVE_K.min(max_k);
    if let Some(k) = a085053_prime_witness(n, verified_k) {
        return A085053Verdict::Witness(k);
    }
    let confirm = A085053_CONFIRM_K.min(max_k);
    if confirm > verified_k {
        // continue from where the sieve stopped
        if let Some(k) = witness_in_range(n, verified_k + 1, confirm) {
            return A085053Verdict::Witness(k);
        }
        return A085053Verdict::Candidate { verified_k: confirm };
    }
    A085053Verdict::Candidate { verified_k }
}

/// Exact membership (every k <= n) — only tractable for small n; used by tests as the oracle.
#[allow(dead_code)]
pub fn check_a085053_exact(n: u64) -> bool {
    matches!(a085053_prime_witness(n, n), None)
}

fn witness_in_range(n: u64, k_from: u64, k_to: u64) -> Option<u64> {
    if n < 2 || k_from > k_to {
        return None;
    }
    let odd = n & 1 == 1;
    let step = if odd { 2u64 } else { 1u64 };
    let mut k = k_from.max(1);
    if odd && k & 1 == 1 {
        k = k.checked_add(1)?;
    }
    if k > k_to {
        return None;
    }
    let mut cand = n.checked_mul(k)?.checked_add(1)?;
    let step_n = n.checked_mul(step);
    loop {
        if is_prime_u64(cand) {
            return Some(k);
        }
        let next_k = k.checked_add(step)?;
        if next_k > k_to {
            return None;
        }
        cand = cand.checked_add(step_n?)?;
        k = next_k;
    }
}

// ───────────────────────────── engine ─────────────────────────────

#[derive(Clone, Debug, serde::Serialize)]
pub struct Hit {
    pub problem_id: String,
    pub liquid_points: u32,
    pub witness: String,
    pub engine: String,
    pub timestamp_ms: u64,
    /// True when the full predicate was verified (always for a000215; for a085053 only
    /// when every k <= n was checked). Sieve survivors carry the verified bound instead.
    pub fully_verified: bool,
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct HunterConfig {
    /// Odd start for the a000215 lane (e.g. 50_000_000_001).
    pub cursor_a000215: u128,
    pub cursor_a085053: u64,
    /// Max share of a core to use: 40 (Eco), 70 (Turbo), 85 (BIG WAY). The rest is slept.
    pub duty_cycle_pct: u8,
    /// 0 = auto (all cores minus one; capped at 4 on phones).
    pub threads: usize,
    pub run_a000215: bool,
    pub run_a085053: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct HunterStats {
    pub running: bool,
    pub threads: usize,
    pub duty_cycle_pct: u8,
    pub cursor_a000215: String,
    pub cursor_a085053: String,
    pub tested: u64,
    pub hits: u64,
    pub rate_per_sec: f64,
    pub elapsed_ms: u64,
}

pub struct HunterEngine {
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    hits: Arc<Mutex<VecDeque<Hit>>>,
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

struct Stats {
    /// a000215 cursor (always odd). `AtomicU128` is nightly-only, and a lock per 2048-item
    /// chunk is free next to the modular exponentiations it guards.
    cursor_a: Mutex<u128>,
    cursor_b: AtomicU64,
    tested: AtomicU64,
    hits: AtomicU64,
    threads: usize,
    duty: AtomicU64,
    started: Instant,
    leases: Option<Mutex<LeaseState>>,
}

struct LaneLease<T> {
    end: T,
    in_flight: usize,
}

struct LeaseState {
    run_a: bool,
    run_b: bool,
    a: Option<LaneLease<u128>>,
    b: Option<LaneLease<u64>>,
}

const CHUNK: u64 = 2048;
const HIT_LIMIT: usize = 500;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl HunterEngine {
    pub fn start(cfg: HunterConfig) -> Arc<Self> {
        Self::start_mode(cfg, false)
    }

    /// Start idle leased lanes. No device-range work is claimed before a complete
    /// start/end pair is installed with `set_lease_ranges`.
    pub fn start_leased(cfg: HunterConfig) -> Arc<Self> {
        Self::start_mode(cfg, true)
    }

    fn start_mode(cfg: HunterConfig, leased: bool) -> Arc<Self> {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        let mobile = cfg!(any(target_os = "android", target_os = "ios"));
        let auto = cores.saturating_sub(1).clamp(1, if mobile { 4 } else { 16 });
        let enabled = cfg.run_a000215 || cfg.run_a085053;
        let threads = if !enabled { 0 } else if cfg.threads == 0 { auto } else { cfg.threads.clamp(1, 64) };
        let duty = cfg.duty_cycle_pct.clamp(5, 100) as u64;
        let stats = Arc::new(Stats {
            cursor_a: Mutex::new(cfg.cursor_a000215 | 1),
            cursor_b: AtomicU64::new(cfg.cursor_a085053.max(2)),
            tested: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            threads,
            duty: AtomicU64::new(duty),
            started: Instant::now(),
            leases: leased.then(|| Mutex::new(LeaseState {
                run_a: cfg.run_a000215, run_b: cfg.run_a085053, a: None, b: None,
            })),
        });
        let hits: Arc<Mutex<VecDeque<Hit>>> = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(!enabled));
        let mut handles = Vec::with_capacity(threads);
        for tid in 0..threads {
            let stats = stats.clone();
            let hits = hits.clone();
            let stop = stop.clone();
            match std::thread::Builder::new()
                .name(format!("lafto-hunter-{tid}"))
                .spawn(move || worker_loop(cfg, stats, hits, stop))
            {
                Ok(h) => handles.push(h),
                Err(e) => tracing::warn!("hunter thread {tid} could not start: {e}"),
            }
        }
        Arc::new(Self { stop, stats, hits, handles: Mutex::new(handles) })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let mut handles = lock_unpoisoned(&self.handles);
        // Wake duty waits before joining any worker. The unpark token also
        // covers cancellation racing with entry into the wait below.
        for h in handles.iter() {
            h.thread().unpark();
        }
        for h in handles.drain(..) {
            let _ = h.join();
        }
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Move the lane start points (e.g. to a hub-issued disjoint lease).
    pub fn set_cursors(&self, a: Option<u128>, b: Option<u64>) {
        // A start-only reset must never bypass a leased engine's end bounds.
        if self.stats.leases.is_some() {
            return;
        }
        if let Some(a) = a {
            *lock_unpoisoned(&self.stats.cursor_a) = a | 1;
        }
        if let Some(b) = b {
            self.stats.cursor_b.store(b.max(2), Ordering::Relaxed);
        }
    }

    /// Install exclusive-end ranges only after the preceding ranges have fully
    /// completed. A000215 uses odd endpoints; A085053 bounds keep n*k+1 exact
    /// throughout the existing confirmation window. Both updates are validated
    /// before either takes effect; None leaves that lane unchanged.
    pub fn set_lease_ranges(&self, a: Option<(u128, u128)>, b: Option<(u64, u64)>) -> Result<(), String> {
        let state = self.stats.leases.as_ref().ok_or("engine is not in leased mode")?;
        let mut state = state.lock().map_err(|_| "lease state lock poisoned".to_string())?;
        let mut cursor_a = self.stats.cursor_a.lock().map_err(|_| "A000215 cursor lock poisoned".to_string())?;
        if self.stopped() { return Err("engine is stopped".into()); }
        if let Some((start, end)) = a {
            if !state.run_a || start <= 5 || start & 1 == 0 || end & 1 == 0 || start >= end || end > u64::MAX as u128 {
                return Err("invalid A000215 lease bounds or disabled lane".into());
            }
            if let Some(previous) = &state.a {
                if previous.in_flight != 0 || *cursor_a < previous.end {
                    return Err("A000215 lease still has unfinished work".into());
                }
                if start < previous.end { return Err("A000215 lease overlaps previous work".into()); }
            }
        }
        if let Some((start, end)) = b {
            if !state.run_b || start < 2 || start >= end || end - 1 > (u64::MAX - 1) / A085053_CONFIRM_K {
                return Err("invalid A085053 lease bounds or disabled lane".into());
            }
            if let Some(previous) = &state.b {
                if previous.in_flight != 0 || self.stats.cursor_b.load(Ordering::Relaxed) < previous.end {
                    return Err("A085053 lease still has unfinished work".into());
                }
                if start < previous.end { return Err("A085053 lease overlaps previous work".into()); }
            }
        }
        if let Some((start, end)) = a {
            *cursor_a = start;
            state.a = Some(LaneLease { end, in_flight: 0 });
        }
        if let Some((start, end)) = b {
            self.stats.cursor_b.store(start, Ordering::Relaxed);
            state.b = Some(LaneLease { end, in_flight: 0 });
        }
        drop(cursor_a);
        drop(state);
        // Release lease state before taking handles: stop() holds handles while
        // joining workers that may need lease state to finish their last chunk.
        for handle in lock_unpoisoned(&self.handles).iter() { handle.thread().unpark(); }
        Ok(())
    }

    /// True for enabled leased lanes with no range, or whose final claimed
    /// chunk has actually finished. Reserved-but-unfinished work is not renewed.
    pub fn lease_needs_work(&self) -> (bool, bool) {
        if self.stopped() { return (false, false); }
        let Some(state) = &self.stats.leases else { return (false, false); };
        let Ok(state) = state.lock() else { return (false, false); };
        let a = state.run_a && state.a.as_ref().map_or(true, |lease| {
            lease.in_flight == 0 && self.stats.cursor_a.lock().map(|c| *c >= lease.end).unwrap_or(false)
        });
        let b = state.run_b && state.b.as_ref().map_or(true, |lease| {
            lease.in_flight == 0 && self.stats.cursor_b.load(Ordering::Relaxed) >= lease.end
        });
        (a, b)
    }

    pub fn set_duty(&self, pct: u8) {
        self.stats.duty.store(pct.clamp(5, 100) as u64, Ordering::Relaxed);
    }

    /// Drain hits recorded since the last call.
    pub fn take_hits(&self) -> Vec<Hit> {
        // Keep the bounded FIFO's backing allocation for the next polling period.
        lock_unpoisoned(&self.hits).drain(..).collect()
    }

    pub fn stats(&self) -> HunterStats {
        let tested = self.stats.tested.load(Ordering::Relaxed);
        let elapsed = self.stats.started.elapsed();
        let secs = elapsed.as_secs_f64().max(1e-6);
        HunterStats {
            running: !self.stopped(),
            threads: self.stats.threads,
            duty_cycle_pct: self.stats.duty.load(Ordering::Relaxed) as u8,
            cursor_a000215: lock_unpoisoned(&self.stats.cursor_a).to_string(),
            cursor_a085053: self.stats.cursor_b.load(Ordering::Relaxed).to_string(),
            tested,
            hits: self.stats.hits.load(Ordering::Relaxed),
            rate_per_sec: tested as f64 / secs,
            elapsed_ms: elapsed.as_millis() as u64,
        }
    }
}

impl Drop for HunterEngine {
    fn drop(&mut self) {
        // Workers own only the stop/stats/queue Arcs, not the controller. Without
        // this final-owner cleanup, dropping JoinHandles would detach active
        // computation indefinitely. Claimed chunks still finish before joining.
        self.stop.store(true, Ordering::Relaxed);
        let handles = self.handles.get_mut().unwrap_or_else(|error| error.into_inner());
        for handle in handles.iter() {
            handle.thread().unpark();
        }
        for handle in handles.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    cfg: HunterConfig,
    stats: Arc<Stats>,
    hits: Arc<Mutex<VecDeque<Hit>>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        let work_start = Instant::now();
        let mut tested = 0u64;
        if let Some((start, count)) = cfg.run_a000215.then(|| claim_a(&stats)).flatten() {
            // Claim the next disjoint chunk of odd n (always odd; `| 1` keeps it so after a lease).
            let mut n = start;
            for _ in 0..count {
                if check_a000215(n) {
                    record(&hits, &stats, "oeis-a000215", A000215_POINTS, format!("n={n}"), "cpu", true);
                }
                n += 2;
            }
            tested += count;
            finish_claim(&stats, true);
        }
        // A claimed chunk always completes. After cancellation, do not claim
        // the next task's chunk; its cursor remains available for the next run.
        if let Some((start, count)) = (cfg.run_a085053 && !stop.load(Ordering::Relaxed)).then(|| claim_b(&stats)).flatten() {
            for n in start..start + count {
                if let A085053Verdict::Candidate { verified_k } = check_a085053(n) {
                    record(
                        &hits,
                        &stats,
                        "oeis-a085053",
                        A085053_POINTS,
                        format!("n={n} (no prime n*k+1 for k<={verified_k})"),
                        "cpu",
                        verified_k >= n,
                    );
                }
            }
            tested += count;
            finish_claim(&stats, false);
        }
        stats.tested.fetch_add(tested, Ordering::Relaxed);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if tested == 0 {
            // No timed polling: installing a lease or stopping the engine wakes
            // every worker, and unpark tokens close the check/park race.
            std::thread::park();
            continue;
        }
        // Duty cycle: sleep so that work occupies at most `duty`% of wall time.
        let duty = stats.duty.load(Ordering::Relaxed).max(1);
        if duty < 100 {
            let work = work_start.elapsed();
            let sleep = work.mul_f64((100 - duty) as f64 / duty as f64).min(Duration::from_millis(250));
            duty_wait(&stop, sleep);
        }
    }
}

fn claim_a(stats: &Stats) -> Option<(u128, u64)> {
    let mut leases = match &stats.leases {
        Some(state) => Some(state.lock().ok()?),
        None => None,
    };
    let mut cursor = stats.cursor_a.lock().ok()?;
    let start = *cursor | 1;
    let count = if let Some(state) = leases.as_mut() {
        let lease = state.a.as_mut()?;
        if start >= lease.end { return None; }
        let count = ((lease.end - start) / 2).min(CHUNK as u128) as u64;
        lease.in_flight += 1;
        count
    } else { CHUNK };
    *cursor = start.saturating_add(2 * count as u128);
    Some((start, count))
}

fn claim_b(stats: &Stats) -> Option<(u64, u64)> {
    if let Some(state) = &stats.leases {
        let mut state = state.lock().ok()?;
        let lease = state.b.as_mut()?;
        let start = stats.cursor_b.load(Ordering::Relaxed);
        if start >= lease.end { return None; }
        let count = (lease.end - start).min(CHUNK);
        stats.cursor_b.store(start + count, Ordering::Relaxed);
        lease.in_flight += 1;
        Some((start, count))
    } else {
        Some((stats.cursor_b.fetch_add(CHUNK, Ordering::Relaxed), CHUNK))
    }
}

fn finish_claim(stats: &Stats, a: bool) {
    if let Some(state) = &stats.leases {
        let mut state = lock_unpoisoned(state);
        if a {
            if let Some(lease) = state.a.as_mut() {
                lease.in_flight = lease.in_flight.saturating_sub(1);
            }
        } else if let Some(lease) = state.b.as_mut() {
            lease.in_flight = lease.in_flight.saturating_sub(1);
        }
    }
}

fn duty_wait(stop: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        // Keep waiting after a spurious wake, preserving the requested duty
        // delay. stop() explicitly unparks every engine worker.
        std::thread::park_timeout(remaining);
    }
}

fn record(hits: &Mutex<VecDeque<Hit>>, stats: &Stats, id: &str, pts: u32, witness: String, engine: &str, verified: bool) {
    stats.hits.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut h) = hits.lock() {
        while h.len() >= HIT_LIMIT {
            h.pop_front();
        }
        h.push_back(Hit {
            problem_id: id.to_string(),
            liquid_points: pts,
            witness,
            engine: engine.to_string(),
            timestamp_ms: now_ms(),
            fully_verified: verified,
        });
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leased_fixture() -> HunterEngine {
        HunterEngine {
            stop: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(Stats {
                cursor_a: Mutex::new(50_000_000_001), cursor_b: AtomicU64::new(50_000_000_000),
                tested: AtomicU64::new(0), hits: AtomicU64::new(0), threads: 0,
                duty: AtomicU64::new(100), started: Instant::now(),
                leases: Some(Mutex::new(LeaseState { run_a: true, run_b: true, a: None, b: None })),
            }),
            hits: Arc::new(Mutex::new(VecDeque::new())), handles: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn leased_ranges_require_completion_and_validate_atomically() {
        let engine = leased_fixture();
        assert_eq!(engine.lease_needs_work(), (true, true));
        assert!(claim_a(&engine.stats).is_none());
        assert!(claim_b(&engine.stats).is_none());
        engine.set_lease_ranges(Some((7, 13)), Some((2, 5))).unwrap();
        engine.set_cursors(Some(999), Some(999));
        assert_eq!(claim_a(&engine.stats), Some((7, 3)));
        assert_eq!(claim_b(&engine.stats), Some((2, 3)));
        assert_eq!(engine.lease_needs_work(), (false, false), "reserved work is not completed work");
        assert!(engine.set_lease_ranges(Some((13, 19)), None).is_err());
        finish_claim(&engine.stats, true);
        assert_eq!(engine.lease_needs_work(), (true, false));
        finish_claim(&engine.stats, false);
        assert_eq!(engine.lease_needs_work(), (true, true));
        assert!(engine.set_lease_ranges(Some((13, 19)), Some((5, u64::MAX))).is_err());
        assert_eq!(*engine.stats.cursor_a.lock().unwrap(), 13);
        assert_eq!(engine.stats.leases.as_ref().unwrap().lock().unwrap().a.as_ref().unwrap().end, 13);
        assert!(engine.set_lease_ranges(Some((7, 13)), None).is_err(), "completed ranges cannot be replayed");
        assert!(engine.set_lease_ranges(Some((13, 18)), None).is_err());
        assert!(engine.set_lease_ranges(Some((u64::MAX as u128 + 2, u64::MAX as u128 + 4)), None).is_err());
        engine.set_lease_ranges(Some((13, 19)), Some((5, 8))).unwrap();
        assert_eq!(claim_a(&engine.stats), Some((13, 3)));
        assert_eq!(claim_b(&engine.stats), Some((5, 3)));
        finish_claim(&engine.stats, true);
        finish_claim(&engine.stats, false);
    }

    #[test]
    fn leased_concurrent_claims_cover_only_the_exclusive_ranges() {
        let engine = leased_fixture();
        let end_a = 7 + 2 * (CHUNK as u128 + 3);
        let end_b = 2 + CHUNK + 5;
        engine.set_lease_ranges(Some((7, end_a)), Some((2, end_b))).unwrap();
        let observed_a = Mutex::new(Vec::new());
        let observed_b = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let (stats, observed_a, observed_b) = (&engine.stats, &observed_a, &observed_b);
                scope.spawn(move || {
                    while let Some((start, count)) = claim_a(stats) {
                        observed_a.lock().unwrap().extend((0..count).map(|i| start + 2 * i as u128));
                        finish_claim(stats, true);
                    }
                    while let Some((start, count)) = claim_b(stats) {
                        observed_b.lock().unwrap().extend(start..start + count);
                        finish_claim(stats, false);
                    }
                });
            }
        });
        let mut observed_a = observed_a.into_inner().unwrap();
        let mut observed_b = observed_b.into_inner().unwrap();
        observed_a.sort_unstable(); observed_b.sort_unstable();
        assert_eq!(observed_a, (7..end_a).step_by(2).collect::<Vec<_>>());
        assert_eq!(observed_b, (2..end_b).collect::<Vec<_>>());
        assert_eq!(engine.lease_needs_work(), (true, true));
        assert_eq!(*engine.stats.cursor_a.lock().unwrap(), end_a);
        assert_eq!(engine.stats.cursor_b.load(Ordering::Relaxed), end_b);
    }

    #[test]
    fn leased_engine_waits_exhausts_and_wakes_for_renewal() {
        let engine = HunterEngine::start_leased(HunterConfig {
            cursor_a000215: 50_000_000_001, cursor_a085053: 50_000_000_000,
            duty_cycle_pct: 100, threads: 1, run_a000215: true, run_a085053: true,
        });
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(engine.stats.tested.load(Ordering::Relaxed), 0);
        assert_eq!(*engine.stats.cursor_a.lock().unwrap(), 50_000_000_001);
        assert_eq!(engine.stats.cursor_b.load(Ordering::Relaxed), 50_000_000_000);
        engine.set_lease_ranges(Some((7, 17)), Some((2, 6))).unwrap();
        let wait_for = |count| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while engine.stats.tested.load(Ordering::Relaxed) < count && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(engine.stats.tested.load(Ordering::Relaxed), count);
        };
        wait_for(9);
        assert_eq!(engine.lease_needs_work(), (true, true));
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(engine.stats.tested.load(Ordering::Relaxed), 9);
        engine.set_lease_ranges(Some((17, 23)), Some((6, 8))).unwrap();
        wait_for(14);
        engine.stop();
        assert_eq!(engine.lease_needs_work(), (false, false));
    }

    #[test]
    fn disabled_engine_creates_no_idle_worker_loop() {
        let engine = HunterEngine::start(HunterConfig {
            cursor_a000215: 7, cursor_a085053: 2, duty_cycle_pct: 100,
            threads: 1, run_a000215: false, run_a085053: false,
        });
        assert!(engine.stopped());
        assert!(engine.handles.lock().unwrap().is_empty());
        assert_eq!(engine.stats().threads, 0);
    }

    #[test]
    fn dropping_last_controller_stops_and_joins_its_worker() {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_finished = finished.clone();
        let worker = std::thread::spawn(move || {
            duty_wait(&worker_stop, Duration::from_secs(3));
            worker_finished.store(true, Ordering::Relaxed);
        });
        let engine = Arc::new(HunterEngine {
            stop: stop.clone(),
            stats: Arc::new(Stats {
                cursor_a: Mutex::new(1), cursor_b: AtomicU64::new(2),
                tested: AtomicU64::new(0), hits: AtomicU64::new(0), threads: 1,
                duty: AtomicU64::new(5), started: Instant::now(), leases: None,
            }),
            hits: Arc::new(Mutex::new(VecDeque::new())),
            handles: Mutex::new(vec![worker]),
        });
        let observer = engine.clone();
        drop(engine);
        assert!(!stop.load(Ordering::Relaxed), "a remaining owner keeps the engine alive");
        drop(observer);
        assert!(stop.load(Ordering::Relaxed));
        assert!(finished.load(Ordering::Relaxed), "last-owner drop must join the worker");
    }

    #[test]
    fn duty_wait_is_wakeable_and_does_not_consume_spurious_wakes() {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, receiver) = std::sync::mpsc::channel();
        let worker_stop = stop.clone();
        let handle = std::thread::spawn(move || {
            ready.send(()).unwrap();
            duty_wait(&worker_stop, Duration::from_secs(3));
        });
        receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        stop.store(true, Ordering::Relaxed);
        let started = Instant::now();
        handle.thread().unpark();
        handle.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "stop should wake the three-second wait");

        // A token unrelated to cancellation must not bypass the duty delay.
        let handle = std::thread::spawn(|| {
            std::thread::current().unpark();
            let started = Instant::now();
            duty_wait(&AtomicBool::new(false), Duration::from_millis(20));
            started.elapsed()
        });
        assert!(handle.join().unwrap() >= Duration::from_millis(20));
    }

    #[test]
    #[ignore = "bounded single-thread client queue and cancellation profile"]
    fn client_cpu_profile() {
        let stats = Stats {
            cursor_a: Mutex::new(1), cursor_b: AtomicU64::new(2),
            tested: AtomicU64::new(0), hits: AtomicU64::new(0), threads: 1,
            duty: AtomicU64::new(5), started: Instant::now(), leases: None,
        };
        let queue = Mutex::new(VecDeque::new());
        let started = Instant::now();
        for n in 0..20_000 {
            record(&queue, &stats, "fixture", 0, n.to_string(), "fixture", false);
        }
        let queue_seconds = started.elapsed().as_secs_f64();
        let queue = queue.lock().unwrap();
        assert_eq!(queue.len(), 500);
        assert_eq!(queue.front().unwrap().witness, "19500");
        assert_eq!(queue.back().unwrap().witness, "19999");
        drop(queue);
        let mut cancellation_ms = Vec::new();
        for _ in 0..3 {
            let engine = HunterEngine::start(HunterConfig {
                cursor_a000215: 50_000_000_001, cursor_a085053: 50_000_000_000,
                duty_cycle_pct: 5, threads: 1, run_a000215: false, run_a085053: true,
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while engine.stats.tested.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(engine.stats.tested.load(Ordering::Relaxed) > 0);
            let stop = Instant::now();
            engine.stop();
            cancellation_ms.push(stop.elapsed().as_secs_f64() * 1000.0);
        }
        println!("CPU_PROFILE queue_20000_seconds={queue_seconds:.6} cancellation_ms={cancellation_ms:?}");
    }

    #[test]
    fn hit_queue_preserves_recent_order_and_reuses_storage() {
        let stats = Arc::new(Stats {
            cursor_a: Mutex::new(1), cursor_b: AtomicU64::new(2),
            tested: AtomicU64::new(0), hits: AtomicU64::new(0), threads: 0,
            duty: AtomicU64::new(5), started: Instant::now(), leases: None,
        });
        let engine = HunterEngine {
            stop: Arc::new(AtomicBool::new(true)), stats,
            hits: Arc::new(Mutex::new(VecDeque::new())), handles: Mutex::new(Vec::new()),
        };
        for n in 0..700 {
            record(&engine.hits, &engine.stats, "fixture", 0, n.to_string(), "fixture", false);
        }
        let capacity = engine.hits.lock().unwrap().capacity();
        let drained = engine.take_hits();
        assert_eq!(drained.len(), HIT_LIMIT);
        assert_eq!(drained.iter().map(|hit| hit.witness.parse::<usize>().unwrap()).collect::<Vec<_>>(), (200..700).collect::<Vec<_>>());
        assert_eq!(engine.hits.lock().unwrap().capacity(), capacity);
        assert!(engine.take_hits().is_empty());
        record(&engine.hits, &engine.stats, "fixture", 0, "next".into(), "fixture", true);
        assert_eq!(engine.take_hits()[0].witness, "next");
        assert_eq!(engine.stats.hits.load(Ordering::Relaxed), 701);
    }

    #[test]
    fn montgomery_matches_reference_on_random_odd_moduli() {
        let mut x: u128 = 0x9e37_79b9_7f4a_7c15;
        let mut seed = |mask: u128| -> u128 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x & mask
        };
        for _ in 0..400 {
            let bits = 8 + (seed(0x7f) as u32) % 88;
            let m = (seed((1u128 << bits) - 1) | 1).max(3);
            let a = seed(m.saturating_sub(1)) % m;
            let b = seed(m.saturating_sub(1)) % m;
            let mont = Mont96::new(m).unwrap();
            let got = mont.from_mont(mont.mul(mont.to_mont(a), mont.to_mont(b)));
            let want = mul_mod_ref(a, b, m);
            assert_eq!(got, want, "a={a} b={b} m={m}");
        }
    }

    #[test]
    fn pow_mod_matches_reference_in_the_50b_lane() {
        for &k in &[6u64, 10, 1001, 1 << 20, 49_999_999_999, 50_000_000_000, 123_456_789_012, 1 << 36, (1 << 40) + 7] {
            let k2 = (k as u128) * (k as u128);
            for &d in &[k2 + 1, k2.wrapping_sub(1)] {
                if d < 3 {
                    continue;
                }
                assert_eq!(pow_mod_u128(2, k, d), pow_mod_ref(2, k, d), "k={k} d={d}");
            }
        }
        // small sanity: 2^10 mod 1023 == 1 (1023 = 2^10 - 1)
        assert_eq!(pow_mod_u128(2, 10, 1023), 1);
        assert_eq!(pow_mod_u128(2, 10, 1024), 0); // even modulus → reference path
    }

    #[test]
    fn a000215_matches_the_typescript_predicate() {
        // Vectors from mobile/tests/engines.test.ts
        for &n in &[5u128, 17, 257, 65537, 101] {
            assert!(!check_a000215(n), "n={n}");
        }
        // brute-force oracle on small n: ((n-1)^4 - 1) | (2^(n-1) - 1) via u128 big ints
        for n in (7u128..2000).step_by(2) {
            let k = n - 1;
            if is_power_of_two(k) {
                assert!(!check_a000215(n));
                continue;
            }
            let m = k * k * k * k - 1;
            let expect = pow_mod_ref(2, k as u64, m) == 1 && pow_mod_ref(2, k as u64, k * k - 1) == 1;
            assert_eq!(check_a000215(n), expect, "n={n}");
        }
    }

    #[test]
    fn is_prime_matches_miller_rabin_vectors() {
        assert!(!is_prime_u64(0));
        assert!(!is_prime_u64(1));
        assert!(is_prime_u64(2));
        assert!(is_prime_u64(3));
        assert!(!is_prime_u64(561)); // Carmichael
        assert!(!is_prime_u64(341_550_071_728_321)); // strong pseudoprime to small bases
        assert!(is_prime_u64(2_305_843_009_213_693_951)); // Mersenne M_61
        assert!(!is_prime_u64(u64::MAX)); // 2^64-1 = 3·5·17·257·641·65537·6700417
    }

    #[test]
    fn a085053_has_no_false_members_below_200() {
        for n in 2..=200u64 {
            assert!(check_a085053_exact(n) == false, "n={n}");
            assert!(matches!(check_a085053(n), A085053Verdict::Witness(_)), "n={n}");
        }
    }

    #[test]
    fn a085053_witness_search_is_bounded_and_correct() {
        // The lane domain is n >= 2: n = 1 is out of scope (1*1+1 = 2 would be a witness).
        assert_eq!(a085053_prime_witness(1, 1), None);
        // n=2: 2*1+1 = 3 is prime → witness at k=1
        assert_eq!(a085053_prime_witness(2, 2), Some(1));
        // odd n only needs even k (odd k makes n*k+1 even >= 4): n=3 → k=2 gives 7
        assert_eq!(a085053_prime_witness(3, 4), Some(2));
        // for a 50B lane value the witness (if any) is found within the sieve
        let n = 50_000_000_000u64;
        let w = a085053_prime_witness(n, A085053_SIEVE_K);
        if let Some(k) = w {
            assert!(is_prime_u64(n * k + 1));
        }
        assert!(matches!(check_a085053(n), A085053Verdict::Witness(_) | A085053Verdict::Candidate { .. }));
    }

    #[test]
    fn engine_runs_and_respects_stop() {
        let engine = HunterEngine::start(HunterConfig {
            cursor_a000215: 50_000_000_001,
            cursor_a085053: 50_000_000_000,
            duty_cycle_pct: 100,
            threads: 2,
            run_a000215: true,
            run_a085053: true,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.stats().tested == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = engine.stats();
        assert!(s.running);
        assert!(s.tested > 0, "engine should make progress: {s:?}");
        assert_eq!(s.threads, 2);
        engine.stop();
        assert!(!engine.stats().running);
    }

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn next_u128(&mut self) -> u128 {
            ((self.next_u64() as u128) << 64) | (self.next_u64() as u128)
        }
    }

    fn mul_u128_wide(a: u128, b: u128) -> (u128, u128) {
        let a_lo = a as u64 as u128;
        let a_hi = a >> 64;
        let b_lo = b as u64 as u128;
        let b_hi = b >> 64;

        let ll = a_lo * b_lo;
        let lh = a_lo * b_hi;
        let hl = a_hi * b_lo;
        let hh = a_hi * b_hi;

        let mid = (ll >> 64) + (lh & 0xffff_ffff_ffff_ffff) + (hl & 0xffff_ffff_ffff_ffff);
        let lo = (ll & 0xffff_ffff_ffff_ffff) | (mid << 64);
        let hi = hh + (lh >> 64) + (hl >> 64) + (mid >> 64);
        (hi, lo)
    }

    /// Independent 256-bit product + restoring binary reduction oracle for (a * b) % m.
    fn mul_mod_u256_oracle(a: u128, b: u128, m: u128) -> u128 {
        assert!(m > 0);
        let (hi, lo) = mul_u128_wide(a, b);
        let mut rem = hi % m;
        for shift in (0..128).rev() {
            let bit = (lo >> shift) & 1;
            let carry = (rem >> 127) != 0;
            let shifted = (rem << 1) | bit;
            rem = if carry || shifted >= m {
                shifted.wrapping_sub(m)
            } else {
                shifted
            };
        }
        rem
    }

    fn add_mod_u128(a: u128, b: u128, m: u128) -> u128 {
        let a = a % m;
        let b = b % m;
        let diff = m - a;
        if b >= diff { b - diff } else { a + b }
    }

    #[test]
    fn mul_mod_ref_near_u128_max_deterministic_and_seeded_properties() {
        let high_bit = 1u128 << 127;
        // Deterministic boundary vectors that previously triggered debug underflow when m > 2^127.
        let deterministic = [
            (u128::MAX - 1, u128::MAX - 1, u128::MAX, 1u128),
            (high_bit + 10, 3, u128::MAX, mul_mod_u256_oracle(high_bit + 10, 3, u128::MAX)),
            (high_bit, high_bit, high_bit + 1, 1),
            (high_bit, 3, high_bit + 1, high_bit - 2),
            (u128::MAX - 2, u128::MAX - 2, u128::MAX - 1, 1),
            (u128::MAX, u128::MAX, u128::MAX, 0),
            (u128::MAX, u128::MAX, 1, 0),
            (u128::MAX, u128::MAX, 2, 1),
            (u128::MAX, u128::MAX, high_bit + 1, mul_mod_u256_oracle(u128::MAX, u128::MAX, high_bit + 1)),
            (high_bit + 7, high_bit + 11, u128::MAX - 159, mul_mod_u256_oracle(high_bit + 7, high_bit + 11, u128::MAX - 159)),
        ];
        for (a, b, m, want) in deterministic {
            assert_eq!(mul_mod_ref(a, b, m), want, "a={a} b={b} m={m}");
            assert_eq!(mul_mod_ref(b, a, m), want, "commutativity a={a} b={b} m={m}");
        }
        // pow_mod_ref / pow_mod_u128 for m > 2^127: 2^127 ≡ -1 (mod 2^127 + 1).
        let m_fermat = high_bit + 1;
        assert_eq!(pow_mod_ref(2, 127, m_fermat), high_bit);
        assert_eq!(pow_mod_u128(2, 254, m_fermat), 1);

        // 1,500 seeded randomized cases with m > 2^127 covering near-2^127, general high-bit, and near-u128::MAX.
        let mut rng = SplitMix64::new(0x1a70_0215_8505_3001);
        for case in 0..1500usize {
            let m = match case % 3 {
                0 => high_bit + 1 + (rng.next_u64() as u128),
                1 => u128::MAX - (rng.next_u64() as u128),
                _ => (rng.next_u128() | high_bit).max(high_bit + 1),
            };
            let a = if case % 5 == 0 { m - 1 - (rng.next_u64() as u128 % 64) } else { rng.next_u128() };
            let b = if case % 7 == 0 { m - 1 - (rng.next_u64() as u128 % 64) } else { rng.next_u128() };
            let c = rng.next_u128();

            let got = mul_mod_ref(a, b, m);
            let want = mul_mod_u256_oracle(a, b, m);
            assert!(got < m, "case={case} got={got} >= m={m}");
            assert_eq!(got, want, "case={case} a={a} b={b} m={m}");
            assert_eq!(mul_mod_ref(b, a, m), got, "commutativity case={case}");
            assert_eq!(mul_mod_ref(a, 0, m), 0, "zero case={case}");
            assert_eq!(mul_mod_ref(a, 1, m), a % m, "identity case={case}");
            let neg_a = if a % m == 0 { 0 } else { m - (a % m) };
            assert_eq!(mul_mod_ref(a, m - 1, m), neg_a, "negation case={case}");
            let lhs = mul_mod_ref(a, add_mod_u128(b, c, m), m);
            let rhs = add_mod_u128(got, mul_mod_ref(a, c, m), m);
            assert_eq!(lhs, rhs, "distributivity case={case}");
        }
    }

    #[test]
    fn check_a000215_above_u32_deterministic_and_seeded_properties() {
        let reference = |n: u128| -> bool {
            if n <= 5 || n & 1 == 0 {
                return false;
            }
            let k = n - 1;
            if is_power_of_two(k) {
                return false;
            }
            let Ok(k_exp) = u64::try_from(k) else {
                return false;
            };
            let k2 = k * k;
            pow_mod_ref(2, k_exp, k2 + 1) == 1 && pow_mod_ref(2, k_exp, k2 - 1) == 1
        };

        // Explicit n > 2^32 cases including 2^32 + 1 (Fermat F_5), 2^40 + 3, > 2^48 (fallback), and u64::MAX (m > 2^127).
        assert!(!check_a000215((1u128 << 32) + 1), "2^32 + 1 is Fermat F_5");
        assert!(!check_a000215((1u128 << 32) + 2), "even n must be rejected");
        assert!(!check_a000215((u64::MAX as u128) + 2), "n > u64::MAX must safely return false");
        for j in 32..=63u32 {
            assert!(!check_a000215((1u128 << j) + 1), "power-of-two k=2^{j} must be excluded");
        }
        let deterministic = [
            (1u128 << 32) + 1,
            (1u128 << 32) + 3,
            (1u128 << 32) + 5,
            (1u128 << 40) + 1,
            (1u128 << 40) + 3,
            (1u128 << 40) + 9,
            (1u128 << 48) + 3, // k^2 + 1 > 2^96 -> reference fallback path
            (1u128 << 63) + 1,
            (1u128 << 63) + 3,
            u64::MAX as u128,  // k^2 + 1 > 2^127 -> exercises fixed mul_mod_ref
        ];
        for n in deterministic {
            assert_eq!(check_a000215(n), reference(n), "deterministic n={n}");
        }

        // 1,024 seeded randomized cases for n > 2^32 across both Mont96 (< 2^48) and > 2^96 fallback regimes.
        let mut rng = SplitMix64::new(0xa000_0215_2027_0040);
        for case in 0..1024usize {
            let n: u128 = match case % 4 {
                // 2^32 < n < 2^48 (Mont96 regime)
                0 => ((1u128 << 32) + (rng.next_u64() as u128 % (1u128 << 46))) | 1,
                // Near 2^40 (50B-scale lane)
                1 => ((1u128 << 40) + (rng.next_u64() as u128 & 0xffff_ffff)) | 1,
                // 2^48 < n < 2^64 (modulus > 2^96, reference fallback)
                2 => ((1u128 << 48) + (rng.next_u64() as u128 % ((1u128 << 63) - (1u128 << 48)))) | 1,
                // Near u64::MAX (modulus > 2^127)
                _ => ((u64::MAX as u128) - (rng.next_u64() as u128 % (1u128 << 40))) | 1,
            };
            assert!(n > (1u128 << 32));
            let k = n - 1;
            let k_exp = k as u64;
            let k2 = k * k;
            // Verify Montgomery vs reference agreement directly whenever d1, d2 < 2^96.
            if k2 + 1 < (1u128 << 96) {
                assert_eq!(pow_mod_u128(2, k_exp, k2 + 1), pow_mod_ref(2, k_exp, k2 + 1), "d2 case={case} n={n}");
                assert_eq!(pow_mod_u128(2, k_exp, k2 - 1), pow_mod_ref(2, k_exp, k2 - 1), "d1 case={case} n={n}");
            }
            assert_eq!(check_a000215(n), reference(n), "case={case} n={n}");
        }
    }

    #[test]
    fn a085053_screening_invariants_deterministic_and_seeded_properties() {
        // Domain and bound edges.
        assert_eq!(a085053_prime_witness(0, 10), None);
        assert_eq!(a085053_prime_witness(1, 10), None);
        assert_eq!(a085053_prime_witness(3, 0), None);
        assert_eq!(a085053_prime_witness(3, 1), None, "k=2 exceeds k_max=1");
        assert_eq!(check_a085053(0), A085053Verdict::Candidate { verified_k: 0 });
        assert_eq!(check_a085053(1), A085053Verdict::Candidate { verified_k: 0 });

        // Regression for odd-n parity in stage-2 confirmation (witness_in_range):
        // 3 * 512 + 1 = 1537 = 29 * 53 (composite), 3 * 514 + 1 = 1543 (prime).
        assert_eq!(witness_in_range(3, 512, 520), Some(514));
        assert_eq!(witness_in_range(3, 513, 520), Some(514));
        assert_eq!(witness_in_range(3, 514, 514), Some(514));
        assert_eq!(witness_in_range(3, 515, 515), None);

        // Overflow boundaries near u64::MAX must never wrap or over-report verified_k.
        let overflow_edges = [
            u64::MAX,
            u64::MAX - 1,
            (u64::MAX - 1) / 2,
            (u64::MAX - 1) / 2 + 1,
            (u64::MAX - 1) / A085053_SIEVE_K,
            (u64::MAX - 1) / A085053_SIEVE_K + 1,
            (u64::MAX - 1) / A085053_CONFIRM_K,
            (u64::MAX - 1) / A085053_CONFIRM_K + 1,
        ];
        let assert_verdict_invariants = |n: u64| {
            let max_k = n.min((u64::MAX - 1) / n);
            let confirm_k = A085053_CONFIRM_K.min(max_k);
            let verdict = check_a085053(n);
            let single_pass = a085053_prime_witness(n, confirm_k);
            match (verdict, single_pass) {
                (A085053Verdict::Witness(k), Some(sk)) => {
                    assert_eq!(k, sk, "two-stage vs single-pass mismatch n={n}");
                    assert!(k >= 1 && k <= confirm_k, "witness out of bounds n={n} k={k}");
                    if n & 1 == 1 {
                        assert_eq!(k & 1, 0, "odd n must produce even witness k n={n} k={k}");
                    }
                    let p = n.checked_mul(k).and_then(|v| v.checked_add(1)).expect("witness must fit u64");
                    assert!(is_prime_u64(p), "n*k+1 must be prime n={n} k={k} p={p}");
                    // Minimality: no smaller k in [1, k) gives a prime.
                    for j in 1..k {
                        if let Some(cand) = n.checked_mul(j).and_then(|v| v.checked_add(1)) {
                            assert!(!is_prime_u64(cand), "non-minimal witness n={n} j={j} < k={k}");
                        }
                    }
                }
                (A085053Verdict::Candidate { verified_k }, None) => {
                    assert_eq!(verified_k, confirm_k, "verified_k must be truthful n={n}");
                    for j in 1..=verified_k {
                        let cand = n.checked_mul(j).and_then(|v| v.checked_add(1)).expect("verified range must fit u64");
                        assert!(!is_prime_u64(cand), "missed prime witness n={n} j={j}");
                    }
                }
                other => panic!("staged verdict disagreed with single-pass for n={n}: {other:?}"),
            }
        };

        for n in overflow_edges {
            assert_verdict_invariants(n);
        }

        // 1,024 seeded randomized cases for check_a085053 invariants across regimes.
        let mut rng = SplitMix64::new(0xa085_0530_2027_0053);
        for case in 0..1024usize {
            let n = match case % 4 {
                0 => 2 + (rng.next_u64() % 10_000),
                1 => 50_000_000_000 + (rng.next_u64() % 10_000_000_000),
                2 => 1_000_000 + (rng.next_u64() % 1_000_000_000),
                _ => {
                    let base = (u64::MAX - 1) / A085053_CONFIRM_K;
                    base.saturating_sub(500) + (rng.next_u64() % 2_000)
                }
            };
            assert_verdict_invariants(n);
        }

        // 1,024 seeded randomized range-splitting checks on witness_in_range (odd/even n and k_from).
        for case in 0..1024usize {
            let n = 2 + (rng.next_u64() % 10_000_000_000);
            let k_from = 1 + (rng.next_u64() % 2_000);
            let span = rng.next_u64() % 64;
            let k_to = k_from + span;
            let mid = k_from + span / 2;
            let expected = (k_from..=k_to).find(|&k| {
                n.checked_mul(k)
                    .and_then(|v| v.checked_add(1))
                    .is_some_and(is_prime_u64)
            });
            let got = witness_in_range(n, k_from, k_to);
            assert_eq!(got, expected, "range oracle mismatch case={case} n={n} [{k_from}, {k_to}]");
            let split = witness_in_range(n, k_from, mid).or_else(|| witness_in_range(n, mid + 1, k_to));
            assert_eq!(split, got, "range split mismatch case={case} n={n} [{k_from}, {mid}, {k_to}]");
        }
    }

    #[test]
    fn poisoned_mutexes_and_defensive_finish_claim_do_not_panic() {
        let engine = leased_fixture();
        // Defensive finish_claim before any lease exists or with in_flight == 0 must not panic.
        finish_claim(&engine.stats, true);
        finish_claim(&engine.stats, false);

        // Poison leases mutex and verify safe error / fallback behavior everywhere.
        let leases_ref = engine.stats.leases.as_ref().unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = leases_ref.lock().unwrap();
            panic!("intentional poison");
        }));
        assert!(engine.set_lease_ranges(Some((7, 13)), None).is_err());
        assert_eq!(engine.lease_needs_work(), (false, false));
        assert_eq!(claim_a(&engine.stats), None);
        assert_eq!(claim_b(&engine.stats), None);
        finish_claim(&engine.stats, true);
        finish_claim(&engine.stats, false);

        // Poison cursor_a, hits, and handles mutexes and verify recovery without panic.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = engine.stats.cursor_a.lock().unwrap();
            panic!("intentional poison");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = engine.hits.lock().unwrap();
            panic!("intentional poison");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = engine.handles.lock().unwrap();
            panic!("intentional poison");
        }));
        assert!(engine.take_hits().is_empty());
        let stats = engine.stats();
        assert_eq!(stats.cursor_a000215, "50000000001");
        engine.stop();
        assert!(engine.stopped());
    }
}
