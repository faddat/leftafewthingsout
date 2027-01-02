//! Bounded GPU screening only. Lease allocation travels through an existing local Iroh tunnel.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
mod backend;
use lafto_protocol::math::a085053_is_candidate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CAP: u64 = 512;
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct State {
    lease: Option<Value>,
    next: u64,
    hub: String,
    peer: String,
}
fn save(path: &Path, s: &State) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(&serde_json::to_vec(s)?)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    // Persist the directory entry as well as the checkpoint contents.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn load_or_recover_state(path: &Path, hub: &str, peer: &str) -> Result<State> {
    let tmp = path.with_extension("tmp");
    match fs::remove_file(&tmp) {
        Ok(()) => {
            eprintln!(
                "recovered from interrupted save: removed leftover {}",
                tmp.display()
            );
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            eprintln!(
                "warning: could not remove leftover temp file {}: {err}",
                tmp.display()
            );
        }
    }

    let fresh = || State {
        hub: hub.to_string(),
        peer: peer.to_string(),
        ..State::default()
    };

    if !path.exists() {
        return Ok(fresh());
    }

    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!(
                "warning: failed to read checkpoint {}: {err}; resetting to fresh state",
                path.display()
            );
            let state = fresh();
            save(path, &state)?;
            return Ok(state);
        }
    };

    match serde_json::from_slice::<State>(&bytes) {
        Ok(state) => {
            if state.hub != hub || state.peer != peer {
                return Err(
                    "resume hub or peer changed: use original settings or a fresh state directory"
                        .into(),
                );
            }
            Ok(state)
        }
        Err(err) => {
            eprintln!(
                "warning: corrupt or truncated checkpoint {}: {err}; resetting to fresh state",
                path.display()
            );
            let state = fresh();
            save(path, &state)?;
            Ok(state)
        }
    }
}
fn event(dir: &Path, value: Value) -> Result<()> {
    let line = serde_json::to_string(&value)?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))?;
    writeln!(f, "{line}")?;
    f.sync_data()?;
    println!("{line}");
    Ok(())
}
fn lease(addr: SocketAddr, peer: &str, span: u64) -> Result<Value> {
    let body = json!({"task":"oeis-a085053","peer":peer,"span":span}).to_string();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    write!(
        stream,
        "POST /work/lease HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )?;
    let mut bytes = Vec::new();
    stream.take(1048577).read_to_end(&mut bytes)?;
    if bytes.len() > 1048576 {
        return Err("oversized hub response".into());
    }
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("invalid HTTP response")?;
    let header = std::str::from_utf8(&bytes[..split])?;
    if header
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        != Some("200")
    {
        return Err("hub refused lease".into());
    }
    if header.to_ascii_lowercase().contains("transfer-encoding:") {
        return Err("unsupported transfer encoding".into());
    }
    Ok(serde_json::from_slice(&bytes[split + 4..])?)
}
fn bounds(l: &Value) -> Result<(u64, u64)> {
    let lo = l["start"].as_u64().ok_or("missing start")?;
    let hi = l["end"].as_u64().ok_or("missing end")?;
    if l["ok"] != true
        || l["task"] != "oeis-a085053"
        || l["lease_id"].is_null()
        || lo < 2
        || hi <= lo
        || hi - 1 > (u64::MAX - 1) / CAP
    {
        return Err("invalid lease or unsafe arithmetic bounds".into());
    }
    Ok((lo, hi))
}
fn backoff() {
    let mut cooling = false;
    let mut polls = 0u64;
    loop {
        let thermal = backend::thermal();
        match thermal {
            Some(0) => return,
            Some(1) if !cooling => {
                thread::sleep(Duration::from_millis(500));
                return;
            }
            _ => cooling = true,
        }
        if polls.is_multiple_of(12) {
            eprintln!("GPU paused: thermal state {thermal:?}; waiting for nominal/cool telemetry");
        }
        thread::sleep(Duration::from_secs(5));
        polls = polls.wrapping_add(1);
    }
}
fn number(name: &str, default: u64) -> Result<u64> {
    match env::var(name) {
        Ok(s) => Ok(s.parse()?),
        Err(_) => Ok(default),
    }
}

fn validate_range(start: u64, count: usize, cap: u64) -> Result<()> {
    if start < 2 || count == 0 || cap == 0 {
        return Err("invalid range: require start >= 2, count >= 1, cap >= 1".into());
    }
    let last = start
        .checked_add((count as u64) - 1)
        .ok_or("range overflow")?;
    if last > (u64::MAX - 1) / cap {
        return Err("range exceeds 64-bit arithmetic bounds".into());
    }
    Ok(())
}

fn self_test(args: &[String]) -> Result<()> {
    let start: u64 = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60_000_000_000);
    let count: usize = args
        .get(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100_000);
    validate_range(start, count, CAP)?;
    let batch = number("LTS_GPU_BATCH", backend::DEFAULT_SAFE_CHUNK as u64)?.clamp(1, 16384)
        as usize;
    let gpu = backend::Gpu::new()?;
    let t_gpu = std::time::Instant::now();
    let mut gpu_flags = Vec::with_capacity(count);
    let mut done = 0usize;
    while done < count {
        let n_chunk = (count - done).min(batch);
        let chunk = gpu.screen(start + done as u64, n_chunk, CAP)?;
        gpu_flags.extend(chunk);
        done += n_chunk;
    }
    let gpu_secs = t_gpu.elapsed().as_secs_f64();

    let t_cpu = std::time::Instant::now();
    let mut mismatches = 0usize;
    let mut candidates = Vec::new();
    for (i, &g) in gpu_flags.iter().enumerate() {
        let n = start + i as u64;
        let c = u32::from(a085053_is_candidate(n, CAP));
        if g != c {
            mismatches += 1;
        }
        if g == 1 {
            candidates.push(n);
        }
    }
    let cpu_secs = t_cpu.elapsed().as_secs_f64();
    let out = json!({
        "event": "gpu_self_test",
        "backend": if cfg!(target_os = "macos") { "metal" } else { "opencl" },
        "start": start,
        "count": count,
        "k_limit": CAP,
        "batch": gpu.effective_batch_size(batch),
        "mismatches": mismatches,
        "candidates": candidates,
        "gpu_seconds": gpu_secs,
        "gpu_rate_per_sec": count as f64 / gpu_secs.max(1e-9),
        "cpu_1t_seconds": cpu_secs,
        "cpu_1t_rate_per_sec": count as f64 / cpu_secs.max(1e-9),
        "speedup_vs_1t_cpu": cpu_secs / gpu_secs.max(1e-9),
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    if mismatches > 0 {
        return Err(format!("GPU/CPU mismatch on {mismatches} inputs").into());
    }
    Ok(())
}

fn bench(args: &[String]) -> Result<()> {
    let start: u64 = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60_000_000_000);
    let count: usize = args
        .get(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100_000);
    let cap: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(CAP);
    validate_range(start, count, cap)?;
    let requested_batch =
        number("LTS_GPU_BATCH", backend::DEFAULT_SAFE_CHUNK as u64)?.clamp(1, 16384) as usize;
    let gpu = backend::Gpu::new()?;
    let t0 = std::time::Instant::now();
    let mut done = 0usize;
    let mut candidates = 0usize;
    while done < count {
        let n_chunk = (count - done).min(requested_batch);
        let flags = gpu.screen(start + done as u64, n_chunk, cap)?;
        if flags.len() != n_chunk || flags.iter().any(|&v| v > 1) {
            return Err("invalid GPU output".into());
        }
        candidates += flags.iter().filter(|&&v| v == 1).count();
        done += n_chunk;
    }
    let elapsed = t0.elapsed();
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let ints_per_sec = count as f64 / elapsed.as_secs_f64().max(1e-9);
    let out = json!({
        "event": "gpu_bench",
        "backend": if cfg!(target_os = "macos") { "metal" } else { "opencl" },
        "start": start,
        "count": count,
        "cap": cap,
        "batch_size": gpu.effective_batch_size(requested_batch),
        "requested_batch_size": requested_batch,
        "elapsed_ms": elapsed_ms,
        "ints_per_sec": ints_per_sec,
        "candidates": candidates,
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("self-test") {
        return self_test(&args);
    }
    if args.get(1).map(String::as_str) == Some("bench") {
        return bench(&args);
    }
    if args.get(1).map(String::as_str) != Some("run") {
        println!("lts-gpu run | lts-gpu self-test [START COUNT] | lts-gpu bench [START COUNT CAP]\nLTS_HUB=http://127.0.0.1:7420 (existing Iroh tunnel)\nLTS_STATE=gpu-state LTS_PEER=rust-gpu LTS_SPAN=100000 LTS_GPU_BATCH=1024\nScreens A085053 only through k<=min(n,512); writes unverified candidates locally. No submissions.");
        return Ok(());
    }
    let hub = env::var("LTS_HUB").unwrap_or_else(|_| "http://127.0.0.1:7420".into());
    let addr: SocketAddr = hub
        .strip_prefix("http://")
        .ok_or("HTTP loopback address required")?
        .parse()?;
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err("hub must be a literal loopback address with a nonzero port".into());
    }
    let peer = env::var("LTS_PEER").unwrap_or_else(|_| "rust-gpu".into());
    let dir = env::var_os("LTS_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| "gpu-state".into());
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("gpu.lock"))?;
    unsafe extern "C" {
        fn flock(fd: i32, op: i32) -> i32;
    }
    use std::os::fd::AsRawFd;
    // SAFETY: `lock` is an open file descriptor owned by this function, and
    // `2 | 4` (`LOCK_EX | LOCK_NB`) is a valid POSIX/BSD `flock` operation mask.
    if unsafe { flock(lock.as_raw_fd(), 2 | 4) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // Match CPU `lts-worker lease` exactly: shared filename, nontruncating
    // writable descriptor, LOCK_EX | LOCK_NB; hold both descriptors until exit.
    let lease_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lease.lock"))?;
    // SAFETY: `lease_lock` is an open file descriptor owned by this function,
    // and `2 | 4` (`LOCK_EX | LOCK_NB`) is a valid `flock` operation mask.
    if unsafe { flock(lease_lock.as_raw_fd(), 2 | 4) } != 0 {
        return Err(format!(
            "state directory is already in use by a lease worker: {}",
            std::io::Error::last_os_error()
        )
        .into());
    }
    let span = number("LTS_SPAN", 100000)?.clamp(1000, 500000000);
    let batch = number("LTS_GPU_BATCH", 1024)?.clamp(1, 16384);
    let path = dir.join("lease.json");
    let mut state = load_or_recover_state(&path, &hub, &peer)?;
    backoff();
    let gpu = backend::Gpu::new()?;
    loop {
        backoff();
        if state.lease.is_none() {
            let l = lease(addr, &peer, span)?;
            state.next = bounds(&l)?.0;
            state.lease = Some(l);
            save(&path, &state)?;
        }
        let l = state.lease.as_ref().ok_or("missing lease")?;
        let (lo, hi) = bounds(l)?;
        if state.next < lo || state.next > hi {
            return Err("invalid resume cursor".into());
        }
        while state.next < hi {
            backoff();
            let start = state.next;
            let count = (hi - start).min(batch) as usize;
            let dispatch = std::time::Instant::now();
            let flags = gpu.screen(start, count, CAP)?;
            let gpu_elapsed = dispatch.elapsed();
            if flags.len() != count || flags.iter().any(|v| *v > 1) {
                return Err("invalid GPU output".into());
            }
            for (i, flag) in flags.into_iter().enumerate() {
                if flag == 1 {
                    event(
                        &dir,
                        json!({"event":"gpu_screen_candidate","task":"oeis-a085053","n":start+i as u64,"screened_k_limit":CAP,"full_predicate_verified":false,"requires_independent_verification":true,"lease_id":l["lease_id"]}),
                    )?;
                }
            }
            state.next = start + count as u64;
            save(&path, &state)?;
            // Brief compositor yield; the next iteration checks pressure before
            // submitting another dispatch rather than imposing a fixed duty cap.
            thread::sleep((gpu_elapsed / 999).min(Duration::from_millis(10)));
        }
        event(
            &dir,
            json!({"event":"lease_screen_complete","lease":l,"k_limit":CAP,"full_predicate_verified":false}),
        )?;
        state.lease = None;
        save(&path, &state)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        compute_hwmon_driver, compute_thermal_zone, plan_safe_chunks, AdaptiveBatch, ARITH,
        DEFAULT_SAFE_CHUNK, MIN_SAFE_CHUNK, TARGET_FRAME_MS,
    };
    use lafto_protocol::math::{a000215_divides, a085053_is_candidate};

    #[test]
    fn thermal_zone_parsing_accepts_compute_and_rejects_peripheral_zones() {
        for accepted in [
            "x86_pkg_temp",
            "X86_PKG_TEMP\n",
            "cpu-thermal",
            "cpu0",
            "cpu_0",
            "gpu_thermal",
            "gpu0",
            "soc-thermal",
            "package_0",
            "cluster1",
            "  CPU  ",
        ] {
            assert!(
                compute_thermal_zone(accepted),
                "expected compute thermal zone to be accepted: {accepted:?}"
            );
        }
        for rejected in [
            "",
            "acpitz",
            "iwlwifi_1",
            "nvme",
            "battery",
            "pch_cannonlake",
            "cpuinfo",
            "gpufoo",
            "socket0",
            "Board",
        ] {
            assert!(
                !compute_thermal_zone(rejected),
                "expected non-compute thermal zone to be rejected: {rejected:?}"
            );
        }
    }

    #[test]
    fn hwmon_driver_filtering_matches_known_compute_drivers_only() {
        for accepted in [
            "coretemp",
            "k10temp",
            "zenpower",
            "amdgpu",
            "nouveau",
            "nvidia",
            "i915",
            "xe",
            "cpu_thermal",
            "gpu_thermal",
            "soc_thermal",
            "intel_soc_dts_thermal",
            "  AMDGPU\n",
        ] {
            assert!(
                compute_hwmon_driver(accepted),
                "expected compute hwmon driver to be accepted: {accepted:?}"
            );
        }
        for rejected in [
            "",
            "nvme",
            "BAT0",
            "iwlwifi_1",
            "acpitz",
            "dell_smm",
            "thinkpad",
            "spd5118",
            "Sensor 2",
        ] {
            assert!(
                !compute_hwmon_driver(rejected),
                "expected non-compute hwmon driver to be rejected: {rejected:?}"
            );
        }
    }

    #[test]
    fn safe_batch_splitting_bounds_chunks_and_covers_range() {
        assert!(plan_safe_chunks(100, 0, 4096).is_empty());

        let chunks = plan_safe_chunks(60_000_000_000, 16_384, 16_384);
        assert_eq!(chunks.len(), 4);
        let mut cursor = 60_000_000_000u64;
        let mut total = 0usize;
        for (start, len) in chunks {
            assert_eq!(start, cursor);
            assert!((1..=DEFAULT_SAFE_CHUNK).contains(&len));
            cursor += len as u64;
            total += len;
        }
        assert_eq!(total, 16_384);

        let uneven = plan_safe_chunks(10, 5000, 2048);
        assert_eq!(uneven, vec![(10, 2048), (2058, 2048), (4106, 904)]);
    }

    #[test]
    fn adaptive_batch_halves_on_timeout_and_overrun_and_recovers_when_fast() {
        let ctrl = AdaptiveBatch::new(16_384);
        assert_eq!(ctrl.current(), DEFAULT_SAFE_CHUNK);
        assert_eq!(ctrl.next_chunk(16_384), DEFAULT_SAFE_CHUNK);
        assert_eq!(ctrl.next_chunk(0), 0);

        // Overrunning 80ms frame budget halves the chunk size down to MIN_SAFE_CHUNK.
        ctrl.on_success(4096, Duration::from_millis(TARGET_FRAME_MS + 25));
        assert_eq!(ctrl.current(), 2048);
        ctrl.on_success(2048, Duration::from_millis(TARGET_FRAME_MS + 50));
        assert_eq!(ctrl.current(), 1024);

        // Fast full-chunk dispatches gently recover without exceeding DEFAULT_SAFE_CHUNK.
        ctrl.on_success(1024, Duration::from_millis(10));
        assert!(ctrl.current() > 1024 && ctrl.current() <= DEFAULT_SAFE_CHUNK);

        // Timeout/error halves all the way down to 1, then returns None.
        let mut cur = ctrl.current();
        while cur > 1 {
            let next = ctrl
                .on_timeout_or_error(cur)
                .expect("should halve while > 1");
            assert_eq!(next, (cur / 2).max(1));
            cur = next;
        }
        assert_eq!(ctrl.on_timeout_or_error(1), None);

        // Floor on slow success respects MIN_SAFE_CHUNK.
        let small = AdaptiveBatch::new(DEFAULT_SAFE_CHUNK);
        small.on_success(MIN_SAFE_CHUNK, Duration::from_millis(TARGET_FRAME_MS + 10));
        assert_eq!(small.current(), MIN_SAFE_CHUNK);
    }

    #[test]
    fn bounds_and_range_validation_reject_unsafe_inputs() {
        let ok_lease = json!({
            "ok": true,
            "task": "oeis-a085053",
            "lease_id": "lease-1",
            "start": 1000u64,
            "end": 2000u64,
        });
        assert_eq!(bounds(&ok_lease).unwrap(), (1000, 2000));

        let bad_start = json!({
            "ok": true,
            "task": "oeis-a085053",
            "lease_id": "lease-2",
            "start": 1u64,
            "end": 100u64,
        });
        assert!(bounds(&bad_start).is_err());

        let overflow = json!({
            "ok": true,
            "task": "oeis-a085053",
            "lease_id": "lease-3",
            "start": (u64::MAX - 1) / CAP,
            "end": (u64::MAX - 1) / CAP + 2,
        });
        assert!(bounds(&overflow).is_err());

        assert!(validate_range(2, 100, CAP).is_ok());
        assert!(validate_range(1, 100, CAP).is_err());
        assert!(validate_range(2, 0, CAP).is_err());
        assert!(validate_range(2, 100, 0).is_err());
        assert!(validate_range(u64::MAX, 2, CAP).is_err());
    }

    #[test]
    fn shader_source_has_balanced_syntax_fast_mulhi_25_prime_wheel_and_a000215() {
        assert!(ARITH.contains("MUL_HI64"));
        assert!(ARITH.contains("mulhi((a), (b))"));
        assert!(ARITH.contains("mul_hi((a), (b))"));
        assert!(ARITH.contains("u128_mod_u64"));
        assert!(ARITH.contains("mont_inv"));
        assert!(ARITH.contains("mont_mul"));
        assert!(ARITH.contains("a000215_screen"));
        assert!(ARITH.contains("97UL"));
        assert!(ARITH.contains("10201UL"));
        // Metal Shading Language does not support IEEE-754 double.
        assert!(!ARITH.contains("double"));

        let mut brace_depth = 0i32;
        let mut paren_depth = 0i32;
        for ch in ARITH.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => {
                    brace_depth -= 1;
                    assert!(brace_depth >= 0, "unmatched closing brace in shader");
                }
                '(' => paren_depth += 1,
                ')' => {
                    paren_depth -= 1;
                    assert!(paren_depth >= 0, "unmatched closing paren in shader");
                }
                _ => {}
            }
        }
        assert_eq!(brace_depth, 0, "unclosed brace in shader");
        assert_eq!(paren_depth, 0, "unclosed paren in shader");
    }

    #[test]
    fn crash_recovery_handles_leftover_tmp_and_corrupt_lease_json() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "lts-gpu-crash-recovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let dir = env::temp_dir().join(unique);
        fs::create_dir_all(&dir).expect("create temp state dir");
        let _guard = TempDirGuard(dir.clone());

        let path = dir.join("lease.json");
        let tmp = path.with_extension("tmp");
        let hub = "http://127.0.0.1:7420";
        let peer = "rust-gpu-test";
        let expected_fresh = State {
            lease: None,
            next: 0,
            hub: hub.to_string(),
            peer: peer.to_string(),
        };

        // 1. Leftover `.tmp` file with no `lease.json` is cleaned up and returns fresh state.
        fs::write(&tmp, br#"{"lease":{"start":100"#).expect("write stale tmp");
        let state = load_or_recover_state(&path, hub, peer).expect("recover from stale tmp only");
        assert_eq!(state, expected_fresh);
        assert!(!tmp.exists(), "leftover .tmp file should be removed");

        // 2. Valid `lease.json` + leftover truncated `.tmp` preserves valid checkpoint and removes `.tmp`.
        let valid_state = State {
            lease: Some(json!({
                "ok": true,
                "task": "oeis-a085053",
                "lease_id": "lease-42",
                "start": 1000u64,
                "end": 2000u64,
            })),
            next: 1500,
            hub: hub.to_string(),
            peer: peer.to_string(),
        };
        save(&path, &valid_state).expect("save valid state");
        assert!(!tmp.exists(), "save should atomically rename .tmp away");
        fs::write(&tmp, b"\x00truncated-half-write").expect("write leftover tmp");
        let resumed =
            load_or_recover_state(&path, hub, peer).expect("resume valid state with stale tmp");
        assert_eq!(resumed, valid_state);
        assert!(!tmp.exists(), "leftover .tmp file should be removed");

        // 3. Valid `lease.json` with changed hub or peer still fails safely.
        assert!(load_or_recover_state(&path, hub, "other-peer").is_err());
        assert!(load_or_recover_state(&path, "http://127.0.0.1:7421", peer).is_err());

        // 4. Truncated, empty, or corrupted `lease.json` (plus leftover `.tmp`) recovers cleanly.
        for payload in [
            &b"{\"lease\":{\"ok\":true,\"start\":1000"[..],
            &b""[..],
            &b"\x00\xff\xfecorrupted-checkpoint"[..],
            &b"{}"[..],
        ] {
            fs::write(&path, payload).expect("write corrupt lease.json");
            fs::write(&tmp, b"partial-tmp").expect("write leftover tmp");
            let recovered =
                load_or_recover_state(&path, hub, peer).expect("recover from corrupt lease.json");
            assert_eq!(recovered, expected_fresh);
            assert!(!tmp.exists(), "leftover .tmp file should be removed");
            let on_disk: State =
                serde_json::from_slice(&fs::read(&path).expect("read rewritten lease.json"))
                    .expect("rewritten lease.json should be valid JSON");
            assert_eq!(on_disk, expected_fresh);
        }
    }

    #[test]
    fn gpu_and_cpu_cross_check_a085053_and_a000215() {
        // Always verify protocol math sanity even on headless hosts without a GPU.
        assert!(!a085053_is_candidate(2, CAP));
        assert!(!a085053_is_candidate(9, CAP));
        assert!(!a000215_divides(3));
        assert!(a000215_divides((1u64 << 32) + 1));
        assert!(!a000215_divides((1u64 << 32) + 3));

        let gpu = match backend::Gpu::new() {
            Ok(gpu) => gpu,
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("no Metal device") || msg.contains("no OpenCL GPU") {
                    eprintln!("skipping live GPU kernel verification ({msg})");
                    return;
                }
                panic!("GPU initialization / shader compilation failed: {msg}");
            }
        };

        // 1. Small, medium, and near-u64-limit A085053 ranges cross-checked against lafto_protocol::math.
        let max_safe_n = (u64::MAX - 1) / CAP;
        for (start, count) in [
            (2u64, 512usize),
            (60_000_000_000u64, 1024usize),
            (max_safe_n - 255, 256usize),
        ] {
            let flags = gpu.screen(start, count, CAP).expect("GPU screen failed");
            assert_eq!(flags.len(), count);
            for (i, &g) in flags.iter().enumerate() {
                let n = start + i as u64;
                let expected = u32::from(a085053_is_candidate(n, CAP));
                assert_eq!(g, expected, "A085053 GPU/CPU mismatch at n={n}");
            }
        }

        // 2. Verify batch=16384 succeeds cleanly via adaptive Metal chunking without failure.
        let large_flags = gpu
            .screen(60_000_000_000, 16_384, CAP)
            .expect("GPU screen with batch=16384 should succeed via adaptive chunking");
        assert_eq!(large_flags.len(), 16_384);
        assert!(large_flags.iter().all(|&v| v <= 1));

        // 3. Cross-check GPU a000215_screen across n < 2^32, n == 2^32 + 1, n > 2^32, and near u64::MAX.
        for (start, count) in [
            (2u64, 256usize),
            ((1u64 << 32) - 4, 24usize),
            (1u64 << 40, 16usize),
            (u64::MAX - 15, 16usize),
        ] {
            let flags = gpu
                .screen_a000215(start, count)
                .expect("GPU a000215_screen failed");
            assert_eq!(flags.len(), count);
            for (i, &g) in flags.iter().enumerate() {
                let n = start + i as u64;
                let expected = u32::from(a000215_divides(n));
                assert_eq!(g, expected, "A000215 GPU/CPU mismatch at n={n}");
            }
        }
    }
}
