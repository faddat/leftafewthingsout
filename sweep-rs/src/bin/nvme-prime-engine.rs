use lafto_sweep::{parent_dir, timestamp};
use memmap2::{Mmap, MmapMut};
use std::{error::Error, fs::{self, OpenOptions}, io::Write, path::PathBuf, sync::atomic::{AtomicU64, Ordering}, thread};

const DEFAULT_BYTES: u64 = 16 * (1 << 30);
const SEGMENT: usize = 1 << 20;
const CHUNK: u64 = 20_000_000;

struct Lock(PathBuf);
impl Drop for Lock { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }

fn prime(bits: &[u8], n: u64) -> bool {
    if n == 2 { return true; }
    if n < 2 || n % 2 == 0 { return false; }
    let bit = n >> 1;
    bits.get((bit >> 3) as usize).is_some_and(|b| (b >> (bit & 7)) & 1 == 0)
}

fn build(map: &mut MmapMut, threads: usize, max: u64) {
    let mut limit = (max as f64).sqrt() as u64;
    while (limit + 1) * (limit + 1) <= max { limit += 1; }
    let mut composite = vec![false; limit as usize + 1];
    let mut primes = Vec::new();
    for p in (3..=limit).step_by(2) {
        if !composite[p as usize] {
            primes.push(p);
            for n in (p * p..=limit).step_by((2 * p) as usize) { composite[n as usize] = true; }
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
                        if p * p > num_hi { break; }
                        let mut start = (p * p).max(num_lo.div_ceil(p) * p);
                        if start % 2 == 0 { start += p; }
                        for n in (start..=num_hi).step_by((2 * p) as usize) {
                            let b = (n >> 1) - bit_lo;
                            bytes[(b >> 3) as usize] |= 1 << (b & 7);
                        }
                    }
                    let seg = offset / SEGMENT;
                    if seg % 1024 == 0 {
                        println!("NVME_SIEVE_PROGRESS | seg={seg}/{total_segments} | ts={}", timestamp());
                    }
                }
            });
        }
    });
}

fn sweep(bits: &Mmap, threads: usize, start: u64, max: u64, a155904: bool) {
    let next = AtomicU64::new(start | 1);
    thread::scope(|scope| {
        for _ in 0..threads {
            let next = &next;
            scope.spawn(move || loop {
                let lo = next.fetch_add(CHUNK, Ordering::Relaxed);
                if lo > max { break; }
                let hi = (lo + CHUNK - 1).min(max);
                for n in (lo..=hi).step_by(2) {
                    let mut found = false;
                    if a155904 {
                        let mut p2 = 2;
                        while p2 < n && !found {
                            let rem = n - p2;
                            let mut q5 = 10;
                            while q5 < rem {
                                if prime(bits, rem - q5) { found = true; break; }
                                q5 *= 2;
                            }
                            p2 *= 2;
                        }
                    } else {
                        found = prime(bits, n);
                        let mut k = 1;
                        while !found && 2 * k * k < n {
                            found = prime(bits, n - 2 * k * k);
                            k += 1;
                        }
                    }
                    if !found {
                        let (id, pts, key) = if a155904 { ("oeis-a155904", 36, "m") } else { ("oeis-a077028", 33, "n") };
                        println!("HIT_CONFIRMED | ts={} | id={id} | pts={pts} | {key}={n}", timestamp());
                    }
                }
                if (lo - (start | 1)) / CHUNK % 250 == 0 {
                    let task = if a155904 { "A155904" } else { "A077028" };
                    println!("NVME_SWEEP_{task} | chunk_verified={lo}..={hi} | max={max} | ts={}", timestamp());
                }
            });
        }
    });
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
        file.set_len(bytes)?;
        // The sidecar lock prevents cooperating engines resizing this file while mapped.
        let mut map = unsafe { MmapMut::map_mut(&file)? };
        build(&mut map, threads, max);
        map.flush()?;
        file.sync_all()?;
        fs::write(&marker, &signature)?;
        println!("NVME_SIEVE_READY | max_prime={max} | ts={}", timestamp());
    } else {
        println!("NVME_SIEVE_REUSED | max_prime={max} | ts={}", timestamp());
    }
    if !sieve_only {
        let bits = unsafe { Mmap::map(&file)? };
        sweep(&bits, threads, a155904_start, max, true);
        sweep(&bits, threads, a077028_start, max, false);
    }
    println!("NVME_PRIME_ENGINE_DONE | ts={}", timestamp());
    Ok(())
}
