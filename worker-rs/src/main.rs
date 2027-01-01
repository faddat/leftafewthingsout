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
    max_f: u32,
    epoch_start: u32,
    epoch_end: u32,
}
struct Config {
    hub: String,
    peer: String,
    dir: PathBuf,
    threads: usize,
    span: u64,
    ram: u64,
    window: u32,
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
    command("sysctl", &["-n", "vm.loadavg"])
        .and_then(|s| s.split_whitespace().find_map(|s| s.parse::<f64>().ok()))
        .unwrap_or(0.0)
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
    let mut pressured = available_memory() < 512 * 1024 * 1024 || load() > cpus as f64 * 1.4;
    if cfg!(target_os = "linux") {
        let limit = if cache.as_ref().is_some_and(|(_, hot)| *hot) {
            72000
        } else {
            82000
        };
        if let Ok(zones) = fs::read_dir("/sys/class/thermal") {
            pressured |= zones
                .flatten()
                .filter(|z| z.file_name().to_string_lossy().starts_with("thermal_zone"))
                .filter_map(|z| {
                    fs::read_to_string(z.path().join("temp"))
                        .ok()?
                        .trim()
                        .parse::<u32>()
                        .ok()
                })
                .any(|t| t >= limit);
        }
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
        pressured |= command("sysctl", &["-n", "kern.memorystatus_vm_pressure_level"])
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|level| level > 1)
            .unwrap_or(false);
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
fn screen(n: u64) -> bool {
    let cap = n.min(4096);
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
fn lease(cfg: &Config) -> Result<()> {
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
            backoff();
            let start = st.next;
            let end = hi.min(start.saturating_add(4096));
            let candidates = thread::scope(|scope| {
                let mut handles = Vec::new();
                for t in 0..cfg.threads {
                    handles.push(scope.spawn(move || {
                        let mut hits = Vec::new();
                        let mut n = start + t as u64;
                        while n < end {
                            if screen(n) {
                                hits.push(n)
                            }
                            n += cfg.threads as u64;
                        }
                        hits
                    }));
                }
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("screen worker panicked"))
                    .collect::<Vec<_>>()
            });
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
fn query_f(table: &[u64], p: &[u128], base: u32, w: u32, f: u32) -> (bool, Vec<Value>) {
    let mut hits = Vec::new();
    let mask = table.len() - 1;
    if pressure() {
        return (false, hits);
    }
    let min = 3 * p[(base + 1) as usize];
    let max = 3 * p[(base + w) as usize];
    for d in 1..f {
        if d % 64 == 0 && pressure() {
            return (false, hits);
        }
        let rem = p[f as usize] - p[d as usize];
        if rem <= min {
            break;
        }
        for e in d..f {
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
                if slot >> 30 == ((h >> 30) | 1) {
                    let a = base + ((slot >> 20) & 1023) as u32;
                    let b = base + ((slot >> 10) & 1023) as u32;
                    let c = base + (slot & 1023) as u32;
                    if p[a as usize] + p[b as usize] + p[c as usize] == target {
                        hits.push(json!({"event":"sextic_equality_verified","a":a,"b":b,"c":c,"d":d,"e":e,"f":f,"arithmetic":"u128 exact"}));
                    }
                }
                i = (i + 1) & mask;
            }
        }
    }
    (true, hits)
}
fn sextic(cfg: &Config) -> Result<()> {
    let path = cfg.dir.join("sextic.json");
    let mut st: State = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        State {
            window: cfg.window,
            max_f: cfg.max_f,
            epoch: cfg.epoch_start,
            epoch_start: cfg.epoch_start,
            epoch_end: cfg.epoch_end,
            ..State::default()
        }
    };
    if st.window != cfg.window
        || st.max_f != cfg.max_f
        || st.epoch_start != cfg.epoch_start
        || st.epoch_end != cfg.epoch_end
    {
        return Err(
            "resume configuration differs: use original window/max-f or a new state directory"
                .into(),
        );
    }
    let w = cfg.window;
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
        let base = st.epoch.checked_mul(w).ok_or("epoch overflow")?;
        if base + w >= cfg.max_f || st.epoch > cfg.epoch_end {
            println!("all configured epochs complete");
            return Ok(());
        }
        if available_memory() < bytes + 1024 * 1024 * 1024 {
            eprintln!("waiting for memory headroom");
            thread::sleep(Duration::from_secs(5));
            continue;
        }
        let mut table = Vec::new();
        table.try_reserve_exact(slots)?;
        table.resize(slots, 0u64);
        for a in 1..=w {
            if pressure() {
                drop(table);
                backoff();
                continue 'epochs;
            }
            for b in a..=w {
                for c in b..=w {
                    let h = mix(p[(base + a) as usize]
                        + p[(base + b) as usize]
                        + p[(base + c) as usize]);
                    let entry = (((h >> 30) | 1) << 30)
                        | ((a as u64) << 20)
                        | ((b as u64) << 10)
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
            let end = (first + cfg.threads as u32).min(cfg.max_f + 1);
            let results = thread::scope(|scope| {
                let mut handles = Vec::new();
                for f in first..end {
                    let table = &table;
                    let p = &p;
                    handles.push(scope.spawn(move || query_f(table, p, base, w, f)));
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
fn main() -> Result<()> {
    let mode = env::args().nth(1).unwrap_or_else(|| "help".into());
    if mode == "help" || mode == "--help" {
        println!("lts-worker lease|sextic\nEnvironment: LTS_HUB=http://127.0.0.1:7420 LTS_STATE=./worker-state LTS_PEER=rust-worker LTS_THREADS=all CPUs LTS_SPAN=100000000 LTS_RAM_MIB=512 LTS_WINDOW=256 LTS_MAX_F=40000 LTS_EPOCH_START=0 LTS_EPOCH_END=39999\nUses an existing local Iroh tunnel. Candidates and exact equalities are persisted locally; no site submissions.");
        return Ok(());
    }
    let hub = env::var("LTS_HUB").unwrap_or_else(|_| "http://127.0.0.1:7420".into());
    let port = hub
        .strip_prefix("http://127.0.0.1:")
        .ok_or("LTS_HUB must be http://127.0.0.1:PORT")?;
    port.parse::<u16>()?;
    let cfg = Config {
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
        window: number("LTS_WINDOW", 256).clamp(1, 1023) as u32,
        max_f: number("LTS_MAX_F", 40000).clamp(3, 40000) as u32,
        epoch_start: number("LTS_EPOCH_START", 0).min(39999) as u32,
        epoch_end: number("LTS_EPOCH_END", 39999).min(39999) as u32,
    };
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
    match mode.as_str() {
        "lease" => lease(&cfg),
        "sextic" => sextic(&cfg),
        _ => Err("expected lease or sextic".into()),
    }
}
