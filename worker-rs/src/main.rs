#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod thermal_shared;
mod governor;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod intel_gpu;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Serialize, Deserialize, Default)]
struct State {
    lease: Option<Value>,
    next: u64,
    epoch: u32,
    f: u32,
    window: u32,
    #[serde(default)]
    mixed_offset: u32,
    max_f: u32,
    epoch_start: u32,
    epoch_end: u32,
}
#[derive(Clone)]
struct Config {
    hub: String,
    peer: String,
    dir: PathBuf,
    threads: usize,
    span: u64,
    ram: u64,
    window: u32,
    mixed_offset: u32,
    max_f: u32,
    epoch_start: u32,
    epoch_end: u32,
}
fn number(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}
fn save(path: &Path, state: &State) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(&serde_json::to_vec(state)?)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}
fn record(dir: &Path, event: Value) -> Result<()> {
    let line = serde_json::to_string(&event)?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))?;
    writeln!(f, "{line}")?;
    f.sync_data()?;
    println!("{line}");
    Ok(())
}
fn post(cfg: &Config, path: &str, payload: Value) -> Result<Value> {
    let out = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--connect-timeout",
            "5",
            "--max-time",
            "30",
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            &payload.to_string(),
            &format!("{}{path}", cfg.hub),
        ])
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "hub request failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn command(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd).args(args).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}
// Unknown memory telemetry is fail-closed for large allocations.
fn available_memory() -> u64 {
    if cfg!(target_os = "linux") {
        return fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("MemAvailable:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(0)
            * 1024;
    }
    #[cfg(target_os = "macos")]
    if let Some(bytes) = macos::available_memory() {
        return bytes;
    }
    if cfg!(target_os = "macos") {
        if let Some(s) = command("vm_stat", &[]) {
            let page = s
                .lines()
                .next()
                .and_then(|l| l.split("page size of ").nth(1))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(4096);
            return s
                .lines()
                .filter(|l| {
                    l.starts_with("Pages free:")
                        || l.starts_with("Pages inactive:")
                        || l.starts_with("Pages speculative:")
                })
                .filter_map(|l| {
                    l.split(':')
                        .nth(1)?
                        .trim()
                        .trim_end_matches('.')
                        .parse::<u64>()
                        .ok()
                })
                .sum::<u64>()
                * page;
        }
    }
    0
}
fn load() -> f64 {
    if cfg!(target_os = "linux") {
        return fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|s| s.parse().ok()))
            .unwrap_or(0.0);
    }
    #[cfg(target_os = "macos")]
    if let Some(value) = macos::load() {
        return value;
    }
    command("sysctl", &["-n", "vm.loadavg"])
        .and_then(|s| s.split_whitespace().find_map(|s| s.parse::<f64>().ok()))
        .unwrap_or_else(|| {static WARN:std::sync::Once=std::sync::Once::new();WARN.call_once(||eprintln!("load telemetry unavailable (native and sysctl); load-based backoff disabled, memory and thermal guards remain"));0.0})
}
fn mac_memory_pressure() -> Option<u32> {
    #[cfg(target_os = "macos")]
    if let Some(level) = macos::memory_pressure() {
        return Some(level);
    }
    command("sysctl", &["-n", "kern.memorystatus_vm_pressure_level"])
        .and_then(|s| s.trim().parse::<u32>().ok())
}
fn hard_temp_cap_mc() -> u32 {
    env::var("LTS_HARD_TEMP_C")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(85)
        .clamp(65, 95)
        * 1000
}

fn evaluate_thermal_cap(temp: Option<u32>, was_hot: bool, hard_cap_mc: u32) -> (bool, bool) {
    let soft_hot_mc = 82_000u32.min(hard_cap_mc);
    let resume_mc = soft_hot_mc.saturating_sub(10_000);
    let hard_breach = temp.is_some_and(|t| t >= hard_cap_mc);
    let hot = hard_breach || temp.is_some_and(|t| t >= if was_hot { resume_mc } else { soft_hot_mc });
    (hot, hard_breach)
}

fn emit_thermal_alert(temp_mc: u32, hard_cap_mc: u32) {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    static LAST_ALERT: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    let mut last = LAST_ALERT.get_or_init(|| Mutex::new(None)).lock().unwrap();
    if last.is_some_and(|w| w.elapsed() < Duration::from_secs(30)) {
        return;
    }
    *last = Some(Instant::now());
    let alert = json!({
        "event": "thermal_alert",
        "package_celsius": temp_mc as f64 / 1000.0,
        "hard_cap_celsius": hard_cap_mc as f64 / 1000.0,
        "resume_celsius": hard_cap_mc.saturating_sub(10_000) as f64 / 1000.0,
        "action": "hard_pause_until_cool",
    });
    eprintln!("{alert}");
    if let Some(dir) = env::var_os("LTS_STATE") {
        let p = PathBuf::from(dir).join("thermal_alert.json");
        let _ = fs::write(&p, serde_json::to_vec_pretty(&alert).unwrap_or_default());
    }
}

// Sample CPU/package sensors at most once per two seconds across all threads.
fn linux_thermal() -> (Option<u32>, bool, std::time::Instant) {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    type Sample = (Instant, Option<u32>, bool);
    static CACHE: OnceLock<Mutex<Option<Sample>>> = OnceLock::new();
    if !cfg!(target_os = "linux") {
        return (None, false, Instant::now());
    }
    let mut cache = CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap();
    if let Some((when, temp, hot)) = *cache {
        if when.elapsed() < Duration::from_secs(2) {
            return (temp, hot, when);
        }
    }
    let was_hot = cache.as_ref().is_some_and(|(_, _, hot)| *hot);
    let mut temps = Vec::new();
    let mut read_temp = |path: PathBuf| {
        if let Some(t) = fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|t| *t > 0 && *t < 150000)
        {
            temps.push(t);
        }
    };
    if let Ok(zones) = fs::read_dir("/sys/class/thermal") {
        for z in zones
            .flatten()
            .filter(|z| z.file_name().to_string_lossy().starts_with("thermal_zone"))
        {
            let kind = fs::read_to_string(z.path().join("type"))
                .unwrap_or_default()
                .to_lowercase();
            if ["cpu", "pkg", "soc", "package", "acpitz"]
                .iter()
                .any(|tag| kind.contains(tag))
            {
                read_temp(z.path().join("temp"));
            }
        }
    }
    if let Ok(devices) = fs::read_dir("/sys/class/hwmon") {
        for dev in devices.flatten() {
            let name = fs::read_to_string(dev.path().join("name")).unwrap_or_default();
            if ["coretemp", "k10temp", "zenpower", "cpu_thermal"]
                .iter()
                .any(|tag| name.contains(tag))
            {
                if let Ok(entries) = fs::read_dir(dev.path()) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if name.starts_with("temp") && name.ends_with("_input") {
                            read_temp(entry.path());
                        }
                    }
                }
            }
        }
    }
    let temp = temps.into_iter().max();
    let hard_cap = hard_temp_cap_mc();
    let (hot_local, hard_breach) = evaluate_thermal_cap(temp, was_hot, hard_cap);
    if hard_breach {
        if let Some(t) = temp {
            emit_thermal_alert(t, hard_cap);
        }
    }
    #[cfg(unix)]
    let hot = hard_breach || thermal_shared::cooldown(temp, was_hot, hot_local);
    #[cfg(not(unix))]
    let hot = hot_local;
    let when = Instant::now();
    *cache = Some((when, temp, hot));
    (temp, hot, when)
}
fn thread_budget(configured: usize) -> usize {
    #[cfg(target_os = "macos")]
    let configured = macos::budget(configured);
    match linux_thermal().0 {
        Some(t) if t >= 70000 => (configured.saturating_mul(82000u32.saturating_sub(t) as usize)
            / 12000)
            .clamp(1, configured),
        _ => configured,
    }
}
// Chunk permits let queued lanes take over when active lanes finish, even if
// an external workload keeps the temperature above the throttling threshold.
static ACTIVE_LANES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct LanePermit;
impl Drop for LanePermit {
    fn drop(&mut self) {
        ACTIVE_LANES.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
fn acquire_lane(configured: usize) -> Option<LanePermit> {
    use std::sync::atomic::Ordering;
    loop {
        if pressure() {
            return None;
        }
        let count = ACTIVE_LANES.load(Ordering::SeqCst);
        if count < thread_budget(configured)
            && ACTIVE_LANES
                .compare_exchange(count, count + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            return Some(LanePermit);
        }
        thread::sleep(Duration::from_millis(20));
    }
}
// Preserve expensive table and in-flight progress through short thermal pauses.
// Return false when memory pressure requires freeing the table.
fn retain_table() -> bool {
    while pressure() {
        if available_memory() < 1024 * 1024 * 1024 {
            return false;
        }
        if cfg!(target_os = "macos") || !linux_thermal().1 {
            return false;
        }
        thread::sleep(Duration::from_secs(2));
    }
    true
}
fn pressure() -> bool {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    static CACHE: OnceLock<Mutex<Option<(Instant, bool)>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap();
    if let Some((when, value)) = *cache {
        if when.elapsed() < Duration::from_secs(2) {
            return value;
        }
    }
    let cpus = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let high_load = load() > cpus as f64 * 1.4;
    #[cfg(target_os = "macos")]
    let high_load = macos::cpu_pressure(cpus, high_load);
    let mut pressured = available_memory() < 512 * 1024 * 1024 || high_load;
    if cfg!(target_os = "linux") {
        pressured |= linux_thermal().1;
        if let Ok(psi) = fs::read_to_string("/proc/pressure/memory") {
            pressured |= psi.lines().any(|l| {
                l.starts_with("full ")
                    && l.split_whitespace()
                        .find_map(|x| x.strip_prefix("avg10=").and_then(|x| x.parse::<f64>().ok()))
                        .unwrap_or(0.0)
                        > 2.0
            });
        }
    } else if cfg!(target_os = "macos") {
        pressured |= command("pmset", &["-g", "therm"]).is_some_and(|s| {
            s.lines().any(|l| {
                l.contains("CPU_Speed_Limit")
                    && l.split('=')
                        .nth(1)
                        .and_then(|v| v.trim().parse::<u32>().ok())
                        .is_some_and(|v| v < 100)
            })
        });
        pressured |= mac_memory_pressure().map(|level|level>1).unwrap_or_else(||{
            static WARN:std::sync::Once=std::sync::Once::new();WARN.call_once(||eprintln!("macOS memory-pressure level unavailable (native and sysctl); using available-memory guard"));false
        });
    }
    *cache = Some((Instant::now(), pressured));
    pressured
}
fn backoff() {
    while pressure() {
        eprintln!("pressure backoff: thermal, memory or CPU pressure");
        thread::sleep(Duration::from_secs(5));
    }
}
fn mul(a: u64, b: u64, m: u64) -> u64 {
    (a as u128 * b as u128 % m as u128) as u64
}
fn pow(mut a: u64, mut e: u64, m: u64) -> u64 {
    let mut r = 1;
    while e > 0 {
        if e & 1 == 1 {
            r = mul(r, a, m)
        }
        a = mul(a, a, m);
        e >>= 1;
    }
    r
}
fn prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for p in [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if n == p {
            return true;
        }
        if n % p == 0 {
            return false;
        }
    }
    let s = (n - 1).trailing_zeros();
    let d = (n - 1) >> s;
    for a in [2, 325, 9375, 28178, 450775, 9780504, 1795265022] {
        if a % n == 0 {
            continue;
        }
        let mut x = pow(a % n, d, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        let mut pass = false;
        for _ in 1..s {
            x = mul(x, x, n);
            if x == n - 1 {
                pass = true;
                break;
            }
        }
        if !pass {
            return false;
        }
    }
    true
}
fn screen_k(n: u64, k_limit: u64) -> bool {
    let cap = n.min(k_limit);
    let step = if n & 1 == 1 { 2 } else { 1 };
    let mut k = step;
    while k <= cap {
        if prime(n * k + 1) {
            return false;
        }
        k += step;
    }
    true
}
fn screen(n: u64) -> bool {
    screen_k(n, 4096)
}
fn bench_screen(args: &[String]) -> Result<()> {
    let start: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(60_000_000_000);
    let count: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let k_limit: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(512);
    let threads = number("LTS_THREADS", thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as u64).clamp(1, 256) as usize;
    let t1 = std::time::Instant::now();
    let mut cands_1t = Vec::new();
    for n in start..start + count {
        if screen_k(n, k_limit) { cands_1t.push(n); }
    }
    let s1 = t1.elapsed().as_secs_f64();
    let tmt = std::time::Instant::now();
    let chunk = (count as usize + threads - 1) / threads;
    let mut cands_mt = Vec::new();
    thread::scope(|sc| {
        let mut hs = Vec::new();
        for tid in 0..threads {
            let lo = start + (tid * chunk) as u64;
            let hi = (lo + chunk as u64).min(start + count);
            if lo >= hi { continue; }
            hs.push(sc.spawn(move || {
                let mut local = Vec::new();
                for n in lo..hi {
                    if screen_k(n, k_limit) { local.push(n); }
                }
                local
            }));
        }
        for h in hs { cands_mt.extend(h.join().unwrap()); }
    });
    cands_mt.sort_unstable();
    let smt = tmt.elapsed().as_secs_f64();
    assert_eq!(cands_1t, cands_mt, "1t and mt screening candidates must match");
    let out = json!({
        "event": "cpu_screen_bench",
        "start": start,
        "count": count,
        "k_limit": k_limit,
        "threads": threads,
        "candidates": cands_1t,
        "single_thread_seconds": s1,
        "single_thread_rate_per_sec": count as f64 / s1.max(1e-9),
        "multi_thread_seconds": smt,
        "multi_thread_rate_per_sec": count as f64 / smt.max(1e-9),
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
fn lease(cfg: &Config) -> Result<()> {
    let mut governor = governor::Governor::new(cfg.threads);
    let path = cfg.dir.join("lease.json");
    let mut st: State = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        State::default()
    };
    loop {
        backoff();
        if st.lease.is_none() {
            let l = post(
                cfg,
                "/work/lease",
                json!({"task":"oeis-a085053","peer":cfg.peer,"span":cfg.span}),
            )?;
            let lo = l["start"].as_u64().ok_or("missing lease start")?;
            let hi = l["end"].as_u64().ok_or("missing lease end")?;
            if l["ok"] != true
                || l["task"] != "oeis-a085053"
                || lo < 2
                || hi <= lo
                || hi - 1 > (u64::MAX - 1) / 4096
            {
                return Err("invalid lease bounds or task".into());
            }
            st.next = lo;
            st.lease = Some(l);
            save(&path, &st)?;
        }
        let l = st.lease.as_ref().unwrap();
        let lo = l["start"].as_u64().ok_or("bad saved start")?;
        let hi = l["end"].as_u64().ok_or("bad saved end")?;
        if lo < 2 || hi <= lo || hi - 1 > (u64::MAX - 1) / 4096 || st.next < lo || st.next > hi {
            return Err("invalid saved lease".into());
        }
        while st.next < hi {
            let chunk_started = std::time::Instant::now();
            let pressure_seen = std::sync::atomic::AtomicBool::new(pressure());
            let throttle_before = governor.enabled().then(governor::package_counters).flatten();
            backoff();
            let start = st.next;
            let end = hi.min(start.saturating_add(262144));
            let threads = governor.threads(thread_budget(cfg.threads));
            let candidates = thread::scope(|scope| {
                let mut handles = Vec::new();
                for t in 0..threads {
                    let pressure_seen = &pressure_seen;
                    handles.push(scope.spawn(move || {
                        let mut hits = Vec::new();
                        let mut n = start + t as u64;
                        let mut screened = 0usize;
                        let mut permit = None;
                        while n < end {
                            if screened % 256 == 0 {
                                drop(permit.take());
                                loop {
                                    if let Some(p) = acquire_lane(cfg.threads) {
                                        permit = Some(p);
                                        break;
                                    }
                                    pressure_seen.store(true, std::sync::atomic::Ordering::Relaxed);
                                    backoff();
                                }
                            }
                            if screen(n) {
                                hits.push(n)
                            }
                            n += threads as u64;
                            screened += 1;
                        }
                        hits
                    }));
                }
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("screen worker panicked"))
                    .collect::<Vec<_>>()
            });
            if governor.enabled() {
                let (temperature, _, sampled_at) = linux_thermal();
                let mut event = governor.finish(end - start, chunk_started.elapsed(), threads,
                    thread_budget(cfg.threads), temperature, sampled_at,
                    pressure_seen.load(std::sync::atomic::Ordering::Relaxed) || pressure(),
                    throttle_before, governor::package_counters());
                event["sample_unix_seconds"] = json!(std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs());
                event["lease_id"] = l["lease_id"].clone();
                governor::publish(&cfg.dir, &event)?;
                record(&cfg.dir, event)?;
            }
            for n in candidates {
                record(
                    &cfg.dir,
                    json!({"event":"candidate","task":"oeis-a085053","n":n,"verified_k":n.min(4096),"full_predicate_verified":n<=4096,"lease_id":l["lease_id"]}),
                )?;
            }
            st.next = end;
            save(&path, &st)?;
            println!("screened [{start},{end}) k<=min(n,4096)");
        }
        record(
            &cfg.dir,
            json!({"event":"lease_screen_complete","lease":st.lease,"k_limit":4096}),
        )?;
        st.lease = None;
        save(&path, &st)?;
    }
}
fn mix(v: u128) -> u64 {
    let mut h = v as u64 ^ ((v >> 64) as u64).wrapping_mul(0x9e3779b97f4a7c15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58476d1ce4e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d049bb133111eb);
    h ^ (h >> 31)
}
#[cfg(test)]
mod sextic_hot_path_tests {
    use super::*;
    fn table(p: &[u128], base: u32, w: u32) -> Vec<u64> {
        let count = w as usize * (w as usize + 1) * (w as usize + 2) / 6;
        let mut table = vec![0; (2 * count).next_power_of_two()];
        let mask = table.len() - 1;
        for a in 1..=w {
            for b in a..=w {
                for c in b..=w {
                    let h = mix(p[(base + a) as usize]
                        + p[(base + b) as usize]
                        + p[(base + c) as usize]);
                    let slot = (((h >> 33) | 1) << 33)
                        | ((a as u64) << 22)
                        | ((b as u64) << 11)
                        | c as u64;
                    let mut i = h as usize & mask;
                    while table[i] != 0 {
                        i = (i + 1) & mask;
                    }
                    table[i] = slot;
                }
            }
        }
        table
    }
    // The original hot path, retained only as an independent reference/benchmark.
    fn original(
        table: &[u64],
        p: &[u128],
        base: u32,
        w: u32,
        f: u32,
        mut hit: impl FnMut([u32; 6]),
    ) {
        let (min, max) = (3 * p[(base + 1) as usize], 3 * p[(base + w) as usize]);
        let mask = table.len() - 1;
        for d in 1..f {
            let rem = p[f as usize] - p[d as usize];
            if rem <= min {
                break;
            }
            let offset =
                p[d as usize..f as usize].partition_point(|&power| power < rem.saturating_sub(max));
            for e in d + offset as u32..f {
                if p[e as usize] >= rem {
                    break;
                }
                let target = rem - p[e as usize];
                if target > max {
                    continue;
                }
                if target < min {
                    break;
                }
                let h = mix(target);
                let mut i = h as usize & mask;
                while table[i] != 0 {
                    let slot = table[i];
                    if slot >> 33 == ((h >> 33) | 1) {
                        let a = base + ((slot >> 22) & 2047) as u32;
                        let b = base + ((slot >> 11) & 2047) as u32;
                        let c = base + (slot & 2047) as u32;
                        if p[a as usize] + p[b as usize] + p[c as usize] == target {
                            hit([a, b, c, d, e, f]);
                        }
                    }
                    i = (i + 1) & mask;
                }
            }
        }
    }
    fn optimized(
        table: &[u64],
        p: &[u128],
        base: u32,
        w: u32,
        f: u32,
        mut hit: impl FnMut([u32; 6]),
    ) {
        let (min, max) = (3 * p[(base + 1) as usize], 3 * p[(base + w) as usize]);
        for d in 1..f {
            let rem = p[f as usize] - p[d as usize];
            if rem <= min || p[d as usize] > rem - min {
                break;
            }
            sextic_query_d(table, p, base, d, f, min, max, &mut hit);
        }
    }
    #[test]
    fn sextic_hot_path_preserves_hits() {
        for exponent in [1u32, 2, 6] {
            for base in [0, 7] {
                let p: Vec<_> = (0..96u128).map(|n| n.pow(exponent)).collect();
                let table = table(&p, base, 12);
                for f in base + 2..96 {
                    let mut old = Vec::new();
                    let mut new = Vec::new();
                    original(&table, &p, base, 12, f, |hit| old.push(hit));
                    optimized(&table, &p, base, 12, f, |hit| new.push(hit));
                    assert_eq!(old, new, "exponent={exponent},base={base},f={f}");
                }
            }
        }
    }
    #[test]
    #[ignore = "explicit bounded single-thread microbenchmark"]
    fn sextic_hot_path_benchmark() {
        let p: Vec<_> = (0..=360u128).map(|n| n.pow(6)).collect();
        let table = table(&p, 0, 96);
        let mut before = Vec::new();
        let mut after = Vec::new();
        for round in 0..6 {
            for optimized_first in [round % 2 == 0, round % 2 != 0] {
                let started = std::time::Instant::now();
                let mut checksum = 0u64;
                for _ in 0..40 {
                    for f in 97..=360 {
                        let mut hit = |h: [u32; 6]| {
                            checksum =
                                checksum.wrapping_add(h.iter().map(|&v| v as u64).sum::<u64>());
                        };
                        if optimized_first {
                            optimized(std::hint::black_box(&table), &p, 0, 96, f, &mut hit);
                        } else {
                            original(std::hint::black_box(&table), &p, 0, 96, f, &mut hit);
                        }
                    }
                }
                std::hint::black_box(checksum);
                if optimized_first {
                    after.push(started.elapsed().as_secs_f64());
                } else {
                    before.push(started.elapsed().as_secs_f64());
                }
            }
        }
        before.sort_by(f64::total_cmp);
        after.sort_by(f64::total_cmp);
        println!(
            "single_thread_sextic median_before_seconds={} median_after_seconds={} speedup={:.3}x",
            before[3],
            after[3],
            before[3] / after[3]
        );
    }
}
// The lower search already guarantees target<=max. One upper-bound check
// replaces the original three residual-bound branches per table probe.
#[inline(always)]
fn sextic_query_d(
    table: &[u64],
    p: &[u128],
    base: u32,
    d: u32,
    f: u32,
    min: u128,
    max: u128,
    mut hit: impl FnMut([u32; 6]),
) {
    let rem = p[f as usize] - p[d as usize];
    if rem <= min {
        return;
    }
    let powers = &p[d as usize..f as usize];
    let first = powers.partition_point(|&power| power < rem.saturating_sub(max));
    let upper = rem - min;
    let mask = table.len() - 1;
    for (offset, &power) in powers[first..].iter().enumerate() {
        if power > upper {
            break;
        }
        let e = d + first as u32 + offset as u32;
        let target = rem - power;
        let h = mix(target);
        let fingerprint = (h >> 33) | 1;
        let mut i = h as usize & mask;
        loop {
            let slot = table[i];
            if slot == 0 {
                break;
            }
            if slot >> 33 == fingerprint {
                let a = base + ((slot >> 22) & 2047) as u32;
                let b = base + ((slot >> 11) & 2047) as u32;
                let c = base + (slot & 2047) as u32;
                if p[a as usize] + p[b as usize] + p[c as usize] == target {
                    hit([a, b, c, d, e, f]);
                }
            }
            i = (i + 1) & mask;
        }
    }
}
fn query_f(
    table: &[u64],
    p: &[u128],
    base: u32,
    w: u32,
    f: u32,
    _lane: usize,
    threads: usize,
) -> (bool, Vec<Value>) {
    let mut hits = Vec::new();
    if !retain_table() {
        return (false, hits);
    }
    let min = 3 * p[(base + 1) as usize];
    let max = 3 * p[(base + w) as usize];
    let mut permit = None;
    for d in 1..f {
        if (d - 1) % 64 == 0 {
            drop(permit.take());
            loop {
                permit = acquire_lane(threads);
                if permit.is_some() {
                    break;
                }
                if !retain_table() {
                    return (false, hits);
                }
            }
        }
        let rem = p[f as usize] - p[d as usize];
        if rem <= min || p[d as usize] > rem - min {
            break;
        }
        sextic_query_d(table, p, base, d, f, min, max, |[a, b, c, d, e, f]| {
            hits.push(json!({"event":"sextic_equality_verified","a":a,"b":b,"c":c,"d":d,"e":e,"f":f,"arithmetic":"u128 exact"}));
        });
    }
    (true, hits)
}

fn sextic_epoch_bounds(epoch: u32, window: u32, offset: u32) -> Result<(u32, u32)> {
    let base = epoch
        .checked_mul(window)
        .and_then(|base| base.checked_add(offset))
        .ok_or("checkpoint epoch multiplication/offset overflow")?;
    let end = base
        .checked_add(window)
        .ok_or("checkpoint epoch window overflow")?;
    Ok((base, end))
}

#[cfg(test)]
mod sextic_checkpoint_bounds_tests {
    use super::sextic_epoch_bounds;

    #[test]
    fn corrupted_checkpoint_bounds_return_errors_without_wrapping() {
        assert_eq!(sextic_epoch_bounds(0, 256, 0).unwrap(), (0, 256));
        assert_eq!(
            sextic_epoch_bounds(39_999, 2046, 0).unwrap(),
            (81_837_954, 81_840_000)
        );
        assert_eq!(
            sextic_epoch_bounds(u32::MAX - 1, 1, 0).unwrap(),
            (u32::MAX - 1, u32::MAX)
        );
        assert!(sextic_epoch_bounds(u32::MAX, 1, 0).is_err());
        assert!(sextic_epoch_bounds(u32::MAX, 2, 0).is_err());
        assert!(sextic_epoch_bounds(u32::MAX / 2046, 2046, 0).is_err());
    }
}

#[cfg(test)]
mod mixed_offset_tests {
    use super::*;

    #[test]
    fn offset_is_explicit_and_rejects_invalid_configuration() {
        assert_eq!(mixed_offset(None, 2046).unwrap(), 0);
        assert_eq!(mixed_offset(Some("0"), 256).unwrap(), 0);
        assert_eq!(mixed_offset(Some("1023"), 2046).unwrap(), 1023);
        for value in ["1", "2046", "-1", "bad", "4294967296", ""] {
            assert!(mixed_offset(Some(value), 2046).is_err());
        }
        assert!(mixed_offset(Some("1023"), 1023).is_err());
    }

    #[test]
    fn alternate_pair_bounds_are_shifted_and_checked() {
        for epoch in 0..19 {
            let (base, end) = sextic_epoch_bounds(epoch, 2046, 1023).unwrap();
            assert_eq!((base / 1023, end / 1023 - 1), (2 * epoch + 1, 2 * epoch + 2));
        }
        assert_eq!(sextic_epoch_bounds(18, 2046, 1023).unwrap(), (37851, 39897));
        assert!(sextic_epoch_bounds(u32::MAX / 2046, 2046, 1023).is_err());
        assert!(sextic_epoch_bounds(1, u32::MAX, 1).is_err());
    }

    #[test]
    fn crossing_triples_from_alternate_pairs_are_disjoint() {
        // Exhaustively model the same half-crossing rule on small windows.
        let triples = |offset| {
            let mut out = std::collections::BTreeSet::new();
            for epoch in 0..4 {
                let (base, _) = sextic_epoch_bounds(epoch, 6, offset).unwrap();
                for a in 1..=3 {
                    for b in a..=6 {
                        for c in b.max(4)..=6 {
                            assert!(out.insert((base + a, base + b, base + c)));
                        }
                    }
                }
            }
            out
        };
        let original = triples(0);
        let alternate = triples(3);
        assert!(!original.is_empty());
        assert_eq!(original.len(), alternate.len());
        assert!(original.is_disjoint(&alternate));
    }

    #[test]
    fn legacy_checkpoint_defaults_to_zero_and_offset_change_cannot_resume() {
        let mut legacy = serde_json::to_value(State {
            window: 2046, max_f: 40000, epoch_end: 18, ..State::default()
        }).unwrap();
        legacy.as_object_mut().unwrap().remove("mixed_offset");
        let mut state: State = serde_json::from_value(legacy).unwrap();
        let mut cfg = Config {
            hub: String::new(), peer: String::new(), dir: PathBuf::new(),
            threads: 1, span: 1000, ram: 0, window: 2046, mixed_offset: 0,
            max_f: 40000, epoch_start: 0, epoch_end: 18,
        };
        assert!(sextic_checkpoint_matches(&state, &cfg));
        cfg.mixed_offset = 1023;
        assert!(!sextic_checkpoint_matches(&state, &cfg));
        state.mixed_offset = 1023;
        let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(sextic_checkpoint_matches(&restored, &cfg));
        cfg.mixed_offset = 0;
        assert!(!sextic_checkpoint_matches(&restored, &cfg));
    }
}

fn sextic_checkpoint_matches(st: &State, cfg: &Config) -> bool {
    st.window == cfg.window
        && st.mixed_offset == cfg.mixed_offset
        && st.max_f == cfg.max_f
        && st.epoch_start == cfg.epoch_start
        && st.epoch_end == cfg.epoch_end
}

fn mixed_offset(value: Option<&str>, window: u32) -> Result<u32> {
    let offset = value.unwrap_or("0").parse::<u32>()?;
    if offset == 0 || (offset == 1023 && window == 2046) {
        Ok(offset)
    } else {
        Err("LTS_MIXED_OFFSET must be 0, or 1023 with LTS_WINDOW=2046".into())
    }
}

fn sextic(cfg: &Config) -> Result<()> {
    let path = cfg.dir.join("sextic.json");
    let mut st: State = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        State {
            window: cfg.window,
            mixed_offset: cfg.mixed_offset,
            max_f: cfg.max_f,
            epoch: cfg.epoch_start,
            epoch_start: cfg.epoch_start,
            epoch_end: cfg.epoch_end,
            ..State::default()
        }
    };
    if !sextic_checkpoint_matches(&st, cfg) {
        return Err("resume configuration differs: use original window/max-f/epochs/mixed-offset or a new state directory".into());
    }
    let w = cfg.window;
    // Width 2046 joins two adjacent 1023-wide shards. Each sorted
    // triple must touch both halves, so neither shard is re-searched.
    let mixed = w == 2046;
    let triples = w as u64 * (w as u64 + 1) * (w as u64 + 2) / 6;
    let slots = (triples * 2).next_power_of_two() as usize;
    let bytes = slots as u64 * 8;
    if bytes > cfg.ram {
        return Err(format!(
            "table requires {bytes} bytes; raise LTS_RAM_MIB or reduce LTS_WINDOW"
        )
        .into());
    }
    let mask = slots - 1;
    let p: Vec<u128> = (0..=cfg.max_f).map(|n| (n as u128).pow(6)).collect();
    'epochs: loop {
        backoff();
        let (base, window_end) = sextic_epoch_bounds(st.epoch, w, cfg.mixed_offset)?;
        if window_end >= cfg.max_f || st.epoch > cfg.epoch_end {
            println!("all configured epochs complete");
            return Ok(());
        }
        if available_memory() < bytes + (bytes / 4).max(1024 * 1024 * 1024) {
            eprintln!("waiting for memory headroom");
            thread::sleep(Duration::from_secs(5));
            continue;
        }
        let mut table = Vec::new();
        table.try_reserve_exact(slots)?;
        // Populate incrementally so pressure can be noticed during allocation.
        while table.len() < slots {
            if !retain_table()
                || available_memory()
                    < (slots - table.len()) as u64 * 8 + (bytes / 8).max(1024 * 1024 * 1024)
            {
                drop(table);
                thread::sleep(Duration::from_secs(5));
                continue 'epochs;
            }
            table.resize((table.len() + 8388608).min(slots), 0u64);
        }
        for a in 1..=if mixed { w / 2 } else { w } {
            if !retain_table() {
                drop(table);
                backoff();
                continue 'epochs;
            }
            for b in a..=w {
                let c0 = if mixed { b.max(w / 2 + 1) } else { b };
                for c in c0..=w {
                    let h = mix(p[(base + a) as usize]
                        + p[(base + b) as usize]
                        + p[(base + c) as usize]);
                    let entry = (((h >> 33) | 1) << 33)
                        | ((a as u64) << 22)
                        | ((b as u64) << 11)
                        | c as u64;
                    let mut i = h as usize & mask;
                    while table[i] != 0 {
                        i = (i + 1) & mask
                    }
                    table[i] = entry;
                }
            }
        }
        println!(
            "sextic epoch={} abc=[{},{}] table_bytes={bytes}",
            st.epoch,
            base + 1,
            base + w
        );
        let mut first = st.f.max(base + 2);
        while first <= cfg.max_f {
            let end = (first + thread_budget(cfg.threads) as u32).min(cfg.max_f + 1);
            let results = thread::scope(|scope| {
                let mut handles = Vec::new();
                for f in first..end {
                    let table = &table;
                    let p = &p;
                    handles.push(scope.spawn(move || {
                        query_f(table, p, base, w, f, (f - first) as usize, cfg.threads)
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().expect("sextic worker panicked"))
                    .collect::<Vec<_>>()
            });
            let mut paused = false;
            for (complete, hits) in results {
                paused |= !complete;
                for hit in hits {
                    record(&cfg.dir, hit)?;
                }
            }
            if paused {
                st.f = first;
                save(&path, &st)?;
                drop(table);
                backoff();
                continue 'epochs;
            }
            st.f = end;
            save(&path, &st)?;
            first = end;
        }
        st.epoch += 1;
        st.f = 0;
        save(&path, &st)?;
    }
}
#[cfg(target_os = "linux")]
fn sample_gpu_file(path: PathBuf) -> Result<()> {
    let mut sampler = intel_gpu::Sampler::default();
    loop {
        let reading = sampler.sample();
        let temp = path.with_extension("tmp");
        fs::write(&temp, serde_json::to_vec(&reading)?)?;
        fs::rename(&temp, &path)?;
        thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(target_os = "linux")]
fn fresh_gpu_file() -> Option<intel_gpu::Reading> {
    let file = fs::File::open(env::var_os("LTS_GPU_SAMPLE")?).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.len() > 65536 || metadata.modified().ok()?.elapsed().ok()? > Duration::from_secs(20) {
        return None;
    }
    let reading: intel_gpu::Reading = serde_json::from_reader(file).ok()?;
    reading.pct.filter(|v| (0.0..=100.0).contains(v))?;
    Some(reading)
}

fn start_heartbeat(cfg: Config, mode: String) {
    thread::spawn(move || {
        use std::time::{Instant, SystemTime};
        let mut previous: Option<(u64, u64, Instant)> = None;
        let mut previous_lease: Option<(Value, u64, Instant)> = None;
        #[cfg(target_os = "linux")]
        let mut gpu_sampler = intel_gpu::Sampler::default();
        loop {
            let sampled = Instant::now();
            let ticks = governor::cpu_ticks();
            let seconds = previous.map(|(_, _, at)| sampled.duration_since(at).as_secs_f64());
            let busy = ticks.zip(previous).and_then(|((total, idle), (t, i, _))| {
                let dt = total.checked_sub(t)?;
                let di = idle.checked_sub(i)?;
                (dt > 0 && di <= dt && seconds.is_some_and(|s| s > 0. && s <= 75.))
                    .then(|| 100.0 * (dt - di) as f64 / dt as f64)
            });
            previous = ticks.map(|(t, i)| (t, i, sampled));
            let total = fs::read_to_string("/proc/meminfo").ok().and_then(|mem| {
                mem.lines()
                    .find(|l| l.starts_with("MemTotal:"))?
                    .split_whitespace()
                    .nth(1)?
                    .parse::<u64>()
                    .ok()
            });
            let free = available_memory();
            let used = total
                .filter(|_| free > 0)
                .map(|kb| (kb * 1024).saturating_sub(free) as f64 / 1073741824.);
            let load = fs::read_to_string("/proc/loadavg")
                .ok()
                .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok());
            let path = cfg.dir.join("lease.json");
            let age = fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .map(|d| d.as_secs_f64());
            let state = fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let lease = state.as_ref().and_then(|s| {
                let l = &s["lease"];
                let (start, end, next) = (l["start"].as_u64()?, l["end"].as_u64()?, s["next"].as_u64()?);
                if end <= start || next < start || next > end || l["lease_id"].is_null() { return None; }
                Some(json!({"id":l["lease_id"],"task":l["task"],"start":start,"end":end,"next":next}))
            });
            let recent = lease.is_some() && age.is_some_and(|s| s <= 120.);
            let rate = if recent {
                lease
                    .as_ref()
                    .zip(previous_lease.as_ref())
                    .and_then(|(l, (id, old, at))| {
                        let dt = sampled.duration_since(*at).as_secs_f64();
                        let next = l["next"].as_u64()?;
                        let identity = json!([l["id"], l["task"], l["start"], l["end"]]);
                        (identity == *id && dt > 0. && dt <= 75.).then_some(())?;
                        Some(next.checked_sub(*old)? as f64 / dt)
                    })
            } else {
                None
            };
            previous_lease = if recent {
                lease.as_ref().map(|l| {
                    (
                        json!([l["id"], l["task"], l["start"], l["end"]]),
                        l["next"].as_u64().unwrap(),
                        sampled,
                    )
                })
            } else {
                None
            };
            // Package throttle counters are mirrored on logical CPUs; deduplicate by package ID.
            let mut packages = std::collections::BTreeMap::<u64, u64>::new();
            if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") {
                for entry in entries.flatten() {
                    let p = entry.path();
                    let package = fs::read_to_string(p.join("topology/physical_package_id"))
                        .ok()
                        .and_then(|s| s.trim().parse::<u64>().ok());
                    let count =
                        fs::read_to_string(p.join("thermal_throttle/package_throttle_count"))
                            .ok()
                            .and_then(|s| s.trim().parse::<u64>().ok());
                    if let Some((id, count)) = package.zip(count) {
                        packages
                            .entry(id)
                            .and_modify(|v| *v = (*v).max(count))
                            .or_insert(count);
                    }
                }
            }
            let throttle = if packages.is_empty() {
                None
            } else {
                packages
                    .values()
                    .try_fold(0u64, |sum, &n| sum.checked_add(n))
            };
            let mut temperatures = Vec::<f64>::new();
            if let Ok(devices) = fs::read_dir("/sys/class/hwmon") {
                for device in devices.flatten() {
                    if let Ok(entries) = fs::read_dir(device.path()) {
                        for entry in entries.flatten() {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if !name.starts_with("temp") || !name.ends_with("_label") {
                                continue;
                            }
                            let label = fs::read_to_string(entry.path()).unwrap_or_default();
                            if !(label.starts_with("Package id")
                                || matches!(label.trim(), "Tdie" | "Tctl"))
                            {
                                continue;
                            }
                            let input = device.path().join(name.replace("_label", "_input"));
                            if let Some(t) = fs::read_to_string(input)
                                .ok()
                                .and_then(|s| s.trim().parse::<f64>().ok())
                                .filter(|t| t.is_finite() && *t > 0. && *t < 150000.)
                            {
                                temperatures.push(t / 1000.);
                            }
                        }
                    }
                }
            }
            #[cfg(target_os = "linux")]
            let gpu = fresh_gpu_file().unwrap_or_else(|| gpu_sampler.sample());
            #[cfg(not(target_os = "linux"))]
            let gpu = intel_gpu::Reading::default();
            let data = json!({"peer":cfg.peer,"status":if pressure(){"backoff"}else{"iroh_worker"},
                "mode":mode,"os":env::consts::OS,"cpu_busy_pct":busy,"cpu_sample_seconds":seconds,"cpu_scope":"whole host, all jobs","cpu_source":"proc_stat_delta",
                "gpu_pct":gpu.pct,"gpu_sample_seconds":gpu.seconds,"gpu_clients":gpu.clients,"gpu_engine_pct":gpu.engines,
                "gpu_source":"proc_fdinfo_drm_engine_delta","gpu_scope":"accessible Intel DRM clients; busiest engine/class",
                "cpu_cores":thread::available_parallelism().ok().map(|n|n.get()),
                "ram_gib":total.map(|kb|kb as f64/1048576.),"ram_used_gib":used,"load_1m":load,
                "package_celsius":temperatures.into_iter().reduce(f64::max),"package_temperature_source":"hwmon package/Tdie/Tctl maximum",
                "package_throttle_count":throttle,"package_throttle_source":"sysfs package_throttle_count, deduplicated by physical package",
                "lease":lease,"lease_age_seconds":age,"lease_stale":!recent,"lease_rate_per_second":rate,
                "lease_rate_scope":"checkpoint cursor advance per second, not verified proofs"});
            if let Err(e) = post(&cfg, "/heartbeat", data) {
                eprintln!("heartbeat failed: {e}");
            }
            thread::sleep(Duration::from_secs(15));
        }
    });
}

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    if env::args().nth(1).as_deref() == Some("gpu-sample") {
        return sample_gpu_file(env::var_os("LTS_GPU_SAMPLE").ok_or("LTS_GPU_SAMPLE required")?.into());
    }
    let args: Vec<String> = env::args().collect();
    let mode = args.get(1).cloned().unwrap_or_else(|| "help".into());
    if mode == "bench" {
        return bench_screen(&args);
    }
    if mode == "help" || mode == "--help" {
        println!("lts-worker lease|sextic|bench\nEnvironment: LTS_HUB=http://127.0.0.1:7420 LTS_STATE=./worker-state LTS_PEER=rust-worker LTS_THREADS=all CPUs LTS_HARD_TEMP_C=85 LTS_SPAN=100000000 LTS_RAM_MIB=512 LTS_WINDOW=256 LTS_MAX_F=40000 LTS_EPOCH_START=0 LTS_EPOCH_END=39999 LTS_MIXED_OFFSET=0\nUses an existing local Iroh tunnel. Candidates and exact equalities are persisted locally; no site submissions.");
        return Ok(());
    }
    let hub = env::var("LTS_HUB").unwrap_or_else(|_| "http://127.0.0.1:7420".into());
    let port = hub
        .strip_prefix("http://127.0.0.1:")
        .ok_or("LTS_HUB must be http://127.0.0.1:PORT")?;
    port.parse::<u16>()?;
    let mut cfg = Config {
        hub,
        peer: env::var("LTS_PEER").unwrap_or_else(|_| "rust-worker".into()),
        dir: env::var_os("LTS_STATE")
            .map(PathBuf::from)
            .unwrap_or_else(|| "worker-state".into()),
        threads: number("LTS_THREADS", thread::available_parallelism()?.get() as u64).clamp(1, 256)
            as usize,
        span: number("LTS_SPAN", 100000000).clamp(1000, 500000000),
        ram: number("LTS_RAM_MIB", 512)
            .checked_mul(1024 * 1024)
            .ok_or("RAM overflow")?,
        window: match number("LTS_WINDOW", 256) {
            n @ (1..=1023 | 2046) => n as u32,
            _ => return Err("window must be 1..1023 or 2046 for mixed triples".into()),
        },
        mixed_offset: 0,
        max_f: number("LTS_MAX_F", 40000).clamp(3, 40000) as u32,
        epoch_start: number("LTS_EPOCH_START", 0).min(39999) as u32,
        epoch_end: number("LTS_EPOCH_END", 39999).min(39999) as u32,
    };
    cfg.mixed_offset = mixed_offset(env::var("LTS_MIXED_OFFSET").ok().as_deref(), cfg.window)?;
    fs::create_dir_all(&cfg.dir)?;
    // Advisory lock is maintained by the open file, released automatically on exit.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cfg.dir.join(format!("{mode}.lock")))?;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    use std::os::fd::AsRawFd;
    if unsafe { flock(lock.as_raw_fd(), 2 | 4) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if env::var("LTS_HEARTBEAT").as_deref() == Ok("1") {
        start_heartbeat(cfg.clone(), mode.clone());
    }
    match mode.as_str() {
        "lease" => lease(&cfg),
        "sextic" => sextic(&cfg),
        _ => Err("expected lease, sextic, or bench".into()),
    }
}

#[cfg(test)]
mod thermal_and_screen_tests {
    use super::*;

    #[test]
    fn hard_temp_cap_enforces_pause_and_hysteresis() {
        // Below soft cap (82C) and hard cap (85C): cool.
        assert_eq!(evaluate_thermal_cap(Some(75_000), false, 85_000), (false, false));
        // Hit hard cap (85C): hot + hard_breach.
        assert_eq!(evaluate_thermal_cap(Some(85_000), false, 85_000), (true, true));
        // Custom lower hard cap (75C): pauses at 75C and resumes below 65C.
        assert_eq!(evaluate_thermal_cap(Some(75_000), false, 75_000), (true, true));
        assert_eq!(evaluate_thermal_cap(Some(70_000), true, 75_000), (true, false));
        assert_eq!(evaluate_thermal_cap(Some(64_000), true, 75_000), (false, false));
    }

    #[test]
    fn screen_k_agrees_with_screen_at_4096() {
        for n in 2..200u64 {
            assert_eq!(screen_k(n, 4096), screen(n));
        }
    }
}
