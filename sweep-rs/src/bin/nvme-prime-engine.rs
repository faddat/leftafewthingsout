#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use lafto_sweep::{parent_dir, timestamp};
use memmap2::{Mmap, MmapMut};
use std::{error::Error, fs::{self, File, OpenOptions}, io::Write, path::PathBuf, sync::atomic::{AtomicU64, Ordering}, thread};

const DEFAULT_BYTES: u64 = 16 * (1 << 30);
const SEGMENT: usize = 1 << 20;
const CHUNK: u64 = 20_000_000;

struct Lock(PathBuf);
impl Drop for Lock { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }

fn prime(bits: &[u8], n: u64) -> bool {
    if n == 2 { return true; }
    if n < 2 || n.is_multiple_of(2) { return false; }
    let bit = n >> 1;
    let Ok(idx) = usize::try_from(bit >> 3) else {
        return false;
    };
    bits.get(idx).is_some_and(|b| (b >> (bit & 7)) & 1 == 0)
}

fn isqrt_u64(n: u64) -> u64 {
    let mut limit = (n as f64).sqrt() as u64;
    while limit.checked_mul(limit).is_none_or(|sq| sq > n) {
        limit -= 1;
    }
    while limit
        .checked_add(1)
        .and_then(|v| v.checked_mul(v))
        .is_some_and(|sq| sq <= n)
    {
        limit += 1;
    }
    limit
}

fn build(map: &mut [u8], threads: usize, max: u64) {
    if map.is_empty() || threads == 0 {
        return;
    }
    let limit = isqrt_u64(max);
    let mut composite = vec![false; limit as usize + 1];
    let mut primes = Vec::new();
    for p in (3..=limit).step_by(2) {
        if !composite[p as usize] {
            primes.push(p);
            if let Some(p2) = p.checked_mul(p) {
                for n in (p2..=limit).step_by((2 * p) as usize) {
                    composite[n as usize] = true;
                }
            }
        }
    }
    let total_segments = map.len().div_ceil(SEGMENT);
    println!("NVME_SIEVE_BUILD | base_primes={} | segs={total_segments} | ts={}", primes.len(), timestamp());
    // Disjoint mutable slices enforce exclusive writes without pointer sharing.
    let per_worker = total_segments.div_ceil(threads) * SEGMENT;
    thread::scope(|scope| {
        for (worker, region) in map.chunks_mut(per_worker).enumerate() {
            let primes = &primes;
            scope.spawn(move || {
                for (local_segment, bytes) in region.chunks_mut(SEGMENT).enumerate() {
                    let offset = worker * per_worker + local_segment * SEGMENT;
                    bytes.fill(0);
                    if offset == 0 { bytes[0] |= 1; }
                    let bit_lo = offset as u64 * 8;
                    let num_lo = 2 * bit_lo + 1;
                    let num_hi = 2 * (bit_lo + bytes.len() as u64 * 8) - 1;
                    for &p in primes {
                        let Some(p2) = p.checked_mul(p) else { break; };
                        if p2 > num_hi { break; }
                        let Some(first_mult) = num_lo.div_ceil(p).checked_mul(p) else {
                            continue;
                        };
                        let mut start = p2.max(first_mult);
                        if start % 2 == 0 {
                            let Some(next) = start.checked_add(p) else { continue; };
                            start = next;
                        }
                        for n in (start..=num_hi).step_by((2 * p) as usize) {
                            let b = (n >> 1) - bit_lo;
                            bytes[(b >> 3) as usize] |= 1 << (b & 7);
                        }
                    }
                    let seg = offset / SEGMENT;
                    if seg.is_multiple_of(1024) {
                        println!("NVME_SIEVE_PROGRESS | seg={seg}/{total_segments} | ts={}", timestamp());
                    }
                }
            });
        }
    });
}

fn is_a155904_representable(bits: &[u8], n: u64) -> bool {
    let mut p2 = 2u64;
    while p2 < n {
        let rem = n - p2;
        let mut q5 = 10u64;
        while q5 < rem {
            if prime(bits, rem - q5) {
                return true;
            }
            let Some(next_q5) = q5.checked_mul(2) else {
                break;
            };
            q5 = next_q5;
        }
        let Some(next_p2) = p2.checked_mul(2) else {
            break;
        };
        p2 = next_p2;
    }
    false
}

fn is_a077028_representable(bits: &[u8], n: u64) -> bool {
    if prime(bits, n) {
        return true;
    }
    let max_covered = (bits.len() as u64).saturating_mul(16).saturating_sub(1).max(2);
    let min_sub = n.saturating_sub(max_covered);
    let mut k = isqrt_u64(min_sub.div_ceil(2)).max(1);
    while let Some(two_k2) = k.checked_mul(k).and_then(|k2| k2.checked_mul(2)) {
        if two_k2 >= n {
            break;
        }
        if prime(bits, n - two_k2) {
            return true;
        }
        k += 1;
    }
    false
}

fn claim_chunk(next: &AtomicU64, max: u64) -> Option<u64> {
    let mut cur = next.load(Ordering::Relaxed);
    loop {
        if cur > max {
            return None;
        }
        let updated = cur.saturating_add(CHUNK);
        match next.compare_exchange_weak(cur, updated, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Some(cur),
            Err(actual) => cur = actual,
        }
    }
}

fn sweep(bits: &[u8], threads: usize, start: u64, max: u64, a155904: bool) {
    let start_odd = start | 1;
    if threads == 0 || start_odd > max {
        return;
    }
    let next = AtomicU64::new(start_odd);
    thread::scope(|scope| {
        for _ in 0..threads {
            let next = &next;
            scope.spawn(move || {
                while let Some(lo) = claim_chunk(next, max) {
                    let hi = lo.saturating_add(CHUNK - 1).min(max);
                    let mut n = lo;
                    loop {
                        let found = if a155904 {
                            is_a155904_representable(bits, n)
                        } else {
                            is_a077028_representable(bits, n)
                        };
                        if !found {
                            let (id, pts, key) = if a155904 { ("oeis-a155904", 36, "m") } else { ("oeis-a077028", 33, "n") };
                            println!("HIT_CONFIRMED | ts={} | id={id} | pts={pts} | {key}={n}", timestamp());
                        }
                        let Some(next_n) = n.checked_add(2) else { break; };
                        if next_n > hi { break; }
                        n = next_n;
                    }
                    if ((lo - start_odd) / CHUNK).is_multiple_of(250) {
                        let task = if a155904 { "A155904" } else { "A077028" };
                        println!("NVME_SWEEP_{task} | chunk_verified={lo}..={hi} | max={max} | ts={}", timestamp());
                    }
                }
            });
        }
    });
}

fn map_sieve_mut(file: &File, expected_bytes: u64) -> Result<MmapMut, Box<dyn Error>> {
    if expected_bytes == 0 || usize::try_from(expected_bytes).is_err() {
        return Err("sieve mapping length must be non-zero and fit in address space".into());
    }
    file.set_len(expected_bytes)?;
    let actual_bytes = file.metadata()?.len();
    if actual_bytes != expected_bytes {
        return Err(format!("sieve file size mismatch after resize: expected {expected_bytes}, got {actual_bytes}").into());
    }
    // SAFETY: The caller holds the exclusive sidecar lock file preventing cooperating processes
    // from mutating or truncating `file` while mapped; no other mapping of `file` exists in this
    // process; and `file` was just resized and verified to have non-zero length `expected_bytes`.
    let map = unsafe { MmapMut::map_mut(file)? };
    if map.len() as u64 != expected_bytes {
        return Err(format!("mapped length mismatch: expected {expected_bytes}, got {}", map.len()).into());
    }
    Ok(map)
}

fn map_sieve_readonly(file: &File, expected_bytes: u64) -> Result<Mmap, Box<dyn Error>> {
    if expected_bytes == 0 || usize::try_from(expected_bytes).is_err() {
        return Err("sieve mapping length must be non-zero and fit in address space".into());
    }
    let actual_bytes = file.metadata()?.len();
    if actual_bytes != expected_bytes {
        return Err(format!("sieve file size mismatch before read map: expected {expected_bytes}, got {actual_bytes}").into());
    }
    // SAFETY: The caller holds the exclusive sidecar lock file preventing cooperating processes
    // from mutating or truncating `file` while mapped; any prior `MmapMut` in this process has
    // already been flushed and dropped; and `file` was verified to have exact length `expected_bytes`.
    let map = unsafe { Mmap::map(file)? };
    if map.len() as u64 != expected_bytes {
        return Err(format!("mapped length mismatch: expected {expected_bytes}, got {}", map.len()).into());
    }
    Ok(map)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut path = PathBuf::from("primes_16G.bin");
    let mut threads = 4usize;
    let mut bytes = DEFAULT_BYTES;
    let mut sieve_only = false;
    let mut a155904_start = 17_179_869_185u64;
    let mut a077028_start = 100_000_001u64;
    let mut positional = 0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bytes" => bytes = args.next().ok_or("missing --bytes")?.parse()?,
            "--threads" => threads = args.next().ok_or("missing --threads")?.parse()?,
            "--a155904-start" => a155904_start = args.next().ok_or("missing start")?.parse()?,
            "--a077028-start" => a077028_start = args.next().ok_or("missing start")?.parse()?,
            "--sieve-only" => sieve_only = true,
            "--help" | "-h" => {
                println!("nvme-prime-engine [FILE] [THREADS] [--bytes N] [--threads N] [--sieve-only] [--a155904-start N] [--a077028-start N]");
                return Ok(());
            }
            s if s.starts_with('-') => return Err(format!("unknown option: {s}").into()),
            _ => { match positional { 0 => path = PathBuf::from(arg), 1 => threads = arg.parse()?, _ => return Err("too many arguments".into()) }; positional += 1; }
        }
    }
    if threads == 0 || threads > 256 { return Err("threads must be in 1..=256".into()); }
    if bytes == 0 || bytes > DEFAULT_BYTES { return Err("bytes must be in 1..=17179869184".into()); }
    if a155904_start < 15 || a077028_start < 3 { return Err("search starts must be >=15 and >=3 respectively".into()); }
    let max = bytes * 16 - 1;
    parent_dir(&path)?;
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let mut lock_file = OpenOptions::new().create_new(true).write(true).open(&lock_path)
        .map_err(|e| format!("cannot acquire {}: {e}; remove stale locks only after confirming no engine runs", lock_path.display()))?;
    let _lock = Lock(lock_path);
    writeln!(lock_file, "{}", std::process::id())?;
    let marker = PathBuf::from(format!("{}.ready", path.display()));
    let signature = format!("lafto-sweep-primes-v1 bytes={bytes}\n");
    let reuse = fs::metadata(&path).is_ok_and(|m| m.len() == bytes)
        && fs::read_to_string(&marker).is_ok_and(|s| s == signature);
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
    println!("NVME_PRIME_ENGINE_START | file={} | bytes={bytes} | max_odd={max} | threads={threads} | ts={}", path.display(), timestamp());
    if !reuse {
        if marker.exists() { fs::remove_file(&marker)?; }
        let mut map = map_sieve_mut(&file, bytes)?;
        build(&mut map, threads, max);
        map.flush()?;
        file.sync_all()?;
        fs::write(&marker, &signature)?;
        println!("NVME_SIEVE_READY | max_prime={max} | ts={}", timestamp());
    } else {
        println!("NVME_SIEVE_REUSED | max_prime={max} | ts={}", timestamp());
    }
    if !sieve_only {
        let bits = map_sieve_readonly(&file, bytes)?;
        sweep(&bits, threads, a155904_start, max, true);
        sweep(&bits, threads, a077028_start, max, false);
    }
    println!("NVME_PRIME_ENGINE_DONE | ts={}", timestamp());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nvme-prime-engine-{}-{tag}.bin", std::process::id()))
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
    fn prime_handles_empty_and_boundary_inputs() {
        assert!(!prime(&[], 0));
        assert!(!prime(&[], 1));
        assert!(prime(&[], 2));
        assert!(!prime(&[], 3));
        assert!(!prime(&[], 4));
        assert!(!prime(&[], u64::MAX));
        assert!(!prime(&[0u8], 17));
        assert!(prime(&[0b0000_0001u8], 3));
        assert!(!prime(&[0b0000_0001u8], 1));
        assert!(!prime(&[0b0000_0001u8], 16));
    }

    #[test]
    fn isqrt_u64_is_exact_at_boundaries() {
        for n in [0u64, 1, 2, 3, 4, 8, 9, 15, 16, u32::MAX as u64, (1u64 << 54) - 1, u64::MAX - 1, u64::MAX] {
            let r = isqrt_u64(n);
            assert!(r.checked_mul(r).is_some_and(|sq| sq <= n), "r^2 > n for n={n}");
            assert!(
                r.checked_add(1).and_then(|v| v.checked_mul(v)).is_none_or(|sq| sq > n),
                "(r+1)^2 <= n for n={n}"
            );
        }
    }

    #[test]
    fn build_handles_empty_zero_threads_and_matches_trial_division() {
        // Empty slice and zero-thread calls must not panic.
        let mut empty = [];
        build(&mut empty, 1, 0);
        let mut small = [0xFFu8; 4];
        build(&mut small, 0, 63);
        assert_eq!(small, [0xFFu8; 4]);

        // Test 1-byte and multi-byte sieves across thread counts.
        for &(byte_len, threads) in &[(1usize, 1usize), (1, 4), (64, 1), (64, 3), (1024, 4)] {
            let mut bits = vec![0xAAu8; byte_len];
            let max = byte_len as u64 * 16 - 1;
            build(&mut bits, threads, max);
            for n in 0..=max {
                assert_eq!(prime(&bits, n), trial_is_prime(n), "len={byte_len} threads={threads} n={n}");
            }
            // Out-of-bounds odd numbers beyond mapped buffer return false.
            assert!(!prime(&bits, max + 2));
        }
    }

    #[test]
    fn goldbach_other_and_a155904_boundary_and_known_hits() {
        let byte_len = 500usize; // covers odds up to 7999
        let max = byte_len as u64 * 16 - 1;
        let mut bits = vec![0u8; byte_len];
        build(&mut bits, 2, max);

        // Famous only known odd non-representable numbers for Goldbach's other conjecture (A077028):
        // 5777 and 5993.
        let a077028_hits: Vec<u64> = (3..=max)
            .step_by(2)
            .filter(|&n| !is_a077028_representable(&bits, n))
            .collect();
        assert_eq!(a077028_hits, vec![5777, 5993]);

        // Small A155904 check: 15 = 3 + 2 + 10 (p=3, 2^1, 5*2^1) is representable; 13 is not
        // since minimum p + 2 + 10 is 2 + 2 + 10 = 14 (or 3 + 2 + 10 = 15).
        assert!(!is_a155904_representable(&bits, 13));
        assert!(is_a155904_representable(&bits, 15));

        // Extreme u64 inputs must not overflow or loop forever.
        for extreme in [0u64, 1, 2, 3, u64::MAX - 1, u64::MAX] {
            let _ = is_a155904_representable(&bits, extreme);
            let _ = is_a077028_representable(&bits, extreme);
        }
    }

    #[test]
    fn mmap_roundtrip_and_file_bounds_enforcement() {
        let path = temp_file("mmap-bounds");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();

        // Zero-length mappings are rejected.
        assert!(map_sieve_mut(&file, 0).is_err());
        assert!(map_sieve_readonly(&file, 0).is_err());
        // Reading an empty file when expecting >0 bytes is rejected.
        assert!(map_sieve_readonly(&file, 64).is_err());

        // Create and populate a 4096-byte mmap sieve (covers up to 65535).
        let bytes = 4096u64;
        let max = bytes * 16 - 1;
        {
            let mut map = map_sieve_mut(&file, bytes).unwrap();
            assert_eq!(map.len(), bytes as usize);
            build(&mut map, 2, max);
            map.flush().unwrap();
        }

        // Mismatched expected lengths (smaller or larger than file) fail cleanly.
        assert!(map_sieve_readonly(&file, bytes - 1).is_err());
        assert!(map_sieve_readonly(&file, bytes + 1).is_err());

        // Exact length succeeds and preserves every bit.
        let ro = map_sieve_readonly(&file, bytes).unwrap();
        assert_eq!(ro.len(), bytes as usize);
        for n in 0..=max {
            assert_eq!(prime(&ro, n), trial_is_prime(n), "mmap mismatch at n={n}");
        }
        assert!(!prime(&ro, max + 2));

        // Edge-case sweeps over real mmap (start > max, threads = 0, small valid range) do not panic.
        sweep(&ro, 0, 3, max, false);
        sweep(&ro, 2, max + 2, max, false);
        sweep(&ro, 2, 15, 255, true);
        sweep(&ro, 2, 3, 255, false);

        drop(ro);
        drop(file);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn randomized_sieve_matches_trial_division_and_lock_cleans_up() {
        let mut rng = 0x4E56_4D45_CAFE_BABEu64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..25 {
            let byte_len = 1 + (next() % 512) as usize;
            let threads = 1 + (next() % 6) as usize;
            let max = byte_len as u64 * 16 - 1;
            let mut bits = vec![0x55u8; byte_len];
            build(&mut bits, threads, max);
            for _ in 0..40 {
                let n = next() % (max + 32);
                let expected = n <= max && trial_is_prime(n) || n == 2;
                assert_eq!(prime(&bits, n), expected, "byte_len={byte_len} n={n}");
            }
        }

        // Verify Lock RAII guard removes lock file on drop.
        let lock_path = temp_file("raii.lock");
        fs::write(&lock_path, "123").unwrap();
        assert!(lock_path.exists());
        {
            let _guard = Lock(lock_path.clone());
        }
        assert!(!lock_path.exists());
    }
}
