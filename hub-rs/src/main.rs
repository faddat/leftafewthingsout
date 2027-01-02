use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tiny_http::{Header, Request, Response, Server, StatusCode};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}
fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_owned()
}
fn n(v: &Value, k: &str, d: i64) -> i64 {
    v[k].as_i64()
        .or_else(|| v[k].as_str().and_then(|x| x.parse().ok()))
        .unwrap_or(d)
}
fn f(v: &Value, k: &str, d: f64) -> f64 {
    v[k].as_f64().unwrap_or(d)
}
fn cut(v: &str, len: usize) -> String {
    v.chars().take(len).collect()
}
fn sha(v: &str) -> String {
    format!("{:x}", Sha256::digest(v.as_bytes()))
}
fn token(len: usize) -> String {
    let mut b = vec![0; len];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn eq(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}
// Match Python json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=True).
fn python_json(v: &Value) -> String {
    match v {
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap(), python_json(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(python_json).collect::<Vec<_>>().join(",")
        ),
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap();
            if f != 0. && (f.abs() < 0.0001 || f.abs() >= 1e16) {
                let raw = format!("{f:e}");
                let (mantissa, exponent) = raw.split_once('e').unwrap();
                let exp: i32 = exponent.parse().unwrap();
                format!(
                    "{}e{}{:#02}",
                    mantissa,
                    if exp < 0 { "-" } else { "+" },
                    exp.abs()
                )
            } else {
                n.to_string()
            }
        }
        _ => v.to_string(),
    }
}
fn canonical(v: &Value) -> String {
    let raw = python_json(v);
    let mut out = String::new();
    for c in raw.chars() {
        if c as u32 >= 127 {
            let mut b = [0; 2];
            for u in c.encode_utf16(&mut b) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        } else {
            out.push(c)
        }
    }
    out
}
fn persist(p: &Path, v: &str) -> std::io::Result<()> {
    let tmp = p.with_extension(format!("tmp.{}", std::process::id()));
    let mut f = fs::File::create(&tmp)?;
    f.write_all(v.as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, p)?;
    if let Some(parent) = p.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}
fn atomic(p: &Path, v: &str) {
    if let Err(error) = persist(p, v) {
        eprintln!("Unable to save {}: {error}", p.display());
    }
}
fn append(p: &Path, v: &Value) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(file, "{}", canonical(v));
    }
}
fn lines(p: &Path) -> Vec<Value> {
    fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}
fn round(v: f64) -> f64 {
    (v * 10000.).round_ties_even() / 10000.
}
/// Protocol economics: 10% of every verified proof's liquid points is credited to the
/// coordinator account (`faddat`); the contributor keeps the remaining 90%.
const DEFAULT_FEE_BPS: i64 = 1000;
const FEE_RECIPIENT_HANDLE: &str = "@faddat";
const FEE_RECIPIENT_ACCOUNT: &str = "faddat";
/// Optional on-chain / Left-to-Solve payout address for the fee share (never required).
fn fee_recipient() -> Value {
    let payout = env::var("LAFTO_FEE_RECIPIENT_ADDRESS").unwrap_or_default();
    json!({"handle":FEE_RECIPIENT_HANDLE,"account":FEE_RECIPIENT_ACCOUNT,"payout_address":payout})
}
fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()))
}
#[cfg(not(unix))]
fn hostname() -> String {
    env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "unknown".into())
}
#[cfg(unix)]
fn hostname() -> String {
    let mut b = [0u8; 256];
    unsafe {
        libc::gethostname(b.as_mut_ptr().cast(), b.len());
    }
    String::from_utf8_lossy(&b)
        .trim_end_matches('\0')
        .to_owned()
}
#[derive(Default)]
struct UtilizationSample {
    at: Option<std::time::Instant>,
    cpu: Option<(u64, u64)>,
    gpu: BTreeMap<String, GpuCounter>,
    output: Value,
}
fn cpu_ticks() -> Option<(u64, u64, usize)> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    // guest and guest_nice are already counted in user/nice; exclude them.
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if fields.len() < 5 {
        return None;
    }
    let cores = text
        .lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .is_some_and(|tail| tail.chars().next().is_some_and(|c| c.is_ascii_digit()))
        })
        .count();
    Some((fields.iter().sum(), fields[3] + fields[4], cores))
}
#[derive(Clone, Debug)]
struct GpuCounter {
    engine: String,
    group: String,
    busy: u64,
    total: Option<u64>,
    capacity: u64,
    owners: BTreeSet<String>,
}
// Kernel ABI: https://docs.kernel.org/gpu/drm-usage-stats.html
fn parse_intel_fdinfo(text: &str, owner: &str) -> BTreeMap<String, GpuCounter> {
    let values: BTreeMap<_, _> = text.lines().filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim())).collect();
    let mut out = BTreeMap::new();
    let Some(driver) = values.get("drm-driver").filter(|v| ["i915", "xe"].contains(v)) else { return out; };
    let (Some(client), Some(device)) = (values.get("drm-client-id"), values.get("drm-pdev")) else { return out; };
    if client.is_empty() || device.is_empty() { return out; }
    for (name, value) in &values {
        let (engine, busy, total, unit) = if let Some(engine) = name.strip_prefix("drm-engine-") {
            let mut parts = value.split_whitespace();
            let Some(n) = parts.next().and_then(|v| v.parse::<u64>().ok()) else { continue; };
            let scale = match parts.next() { Some("ns") => 1, Some("us") => 1_000, Some("ms") => 1_000_000, _ => continue };
            if parts.next().is_some() { continue; }
            let Some(ns) = n.checked_mul(scale) else { continue; };
            (engine, ns, None, "ns")
        } else if let Some(engine) = name.strip_prefix("drm-cycles-") {
            // Prefer engine-time when a driver exports both forms for an engine.
            if values.contains_key(format!("drm-engine-{engine}").as_str()) { continue; }
            let Some(busy) = value.parse::<u64>().ok() else { continue; };
            let Some(total) = values.get(format!("drm-total-cycles-{engine}").as_str()).and_then(|v| v.parse::<u64>().ok()) else { continue; };
            (engine, busy, Some(total), "cycles")
        } else { continue; };
        if engine.is_empty() { continue; }
        let capacity = match values.get(format!("drm-engine-capacity-{engine}").as_str()) {
            Some(v) => match v.parse::<u64>() { Ok(n) if n > 0 => n, _ => continue },
            None => 1,
        };
        let group = format!("{driver}:{device}:{engine}");
        out.insert(format!("{driver}:{device}:{client}:{engine}:{unit}"), GpuCounter {
            engine: engine.into(), group, busy, total, capacity,
            owners: BTreeSet::from([owner.to_owned()]),
        });
    }
    out
}
fn merge_gpu_counters(target: &mut BTreeMap<String, GpuCounter>, incoming: BTreeMap<String, GpuCounter>) {
    for (key, value) in incoming {
        target.entry(key).and_modify(|old| {
            old.busy = old.busy.max(value.busy);
            old.total = old.total.max(value.total);
            old.owners.extend(value.owners.iter().cloned());
        }).or_insert(value);
    }
}
fn intel_gpu_counters() -> (BTreeMap<String, GpuCounter>, usize) {
    let mut counters = BTreeMap::new();
    let mut processes = HashSet::new();
    let Ok(entries) = fs::read_dir("/proc") else { return (counters, 0); };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()) { continue; }
        let dir = entry.path();
        if fs::read_to_string(dir.join("comm")).unwrap_or_default().trim() != "lts-gpu" { continue; }
        let Ok(stat) = fs::read_to_string(dir.join("stat")) else { continue; };
        let Some(start) = stat.rsplit_once(") ").and_then(|(_, tail)| tail.split_whitespace().nth(19)) else { continue; };
        let owner = format!("{}:{start}", entry.file_name().to_string_lossy());
        let Ok(fds) = fs::read_dir(dir.join("fdinfo")) else { continue; };
        for fd in fds.flatten() {
            let Ok(text) = fs::read_to_string(fd.path()) else { continue; };
            let parsed = parse_intel_fdinfo(&text, &owner);
            if !parsed.is_empty() { processes.insert(owner.clone()); }
            // A shared DRM file can appear in several processes as well as dup'd FDs.
            merge_gpu_counters(&mut counters, parsed);
        }
    }
    (counters, processes.len())
}
fn gpu_usage(current: &mut BTreeMap<String, GpuCounter>, previous: &BTreeMap<String, GpuCounter>, seconds: f64, process_count: usize) -> Option<Value> {
    if !seconds.is_finite() || seconds <= 0. { return None; }
    let mut engines: BTreeMap<String, f64> = BTreeMap::new();
    let mut groups: BTreeMap<String, f64> = BTreeMap::new();
    for (key, counter) in current {
        let Some(old) = previous.get(key) else { continue; };
        if old.owners != counter.owners || old.capacity != counter.capacity { continue; }
        // DRM permits temporary regressions: keep the high-water mark until catch-up.
        counter.busy = counter.busy.max(old.busy);
        let delta = counter.busy - old.busy;
        let denominator = match (counter.total, old.total) {
            (None, None) => seconds * 1e9,
            (Some(total), Some(before)) => {
                counter.total = Some(total.max(before));
                if total <= before { continue; }
                (total - before) as f64
            }
            _ => continue,
        };
        let pct = delta as f64 / denominator * 100.;
        *engines.entry(counter.engine.clone()).or_default() += pct;
        *groups.entry(counter.group.clone()).or_default() += pct / counter.capacity as f64;
    }
    if engines.is_empty() { return None; }
    let total = engines.values().sum::<f64>();
    let busiest = groups.values().copied().fold(0., f64::max).clamp(0., 100.);
    for pct in engines.values_mut() { *pct = (*pct * 10.).round() / 10.; }
    Some(json!({"percent":(total*10.).round()/10.,"busiest_engine_percent":(busiest*10.).round()/10.,"engine_percent":engines,"sample_seconds":seconds,"process_count":process_count,"source":"proc_fdinfo","label":"lts-gpu Intel aggregate engine utilization (%)"}))
}
fn add_gpu_percent(v: &mut Value, busy: &[f64]) {
    let valid: Vec<_> = busy.iter().copied().filter(|n| n.is_finite() && (0. ..=100.).contains(n)).collect();
    if !valid.is_empty() {
        v["gpu_pct"] = json!((valid.iter().sum::<f64>() / valid.len() as f64 * 10.).round() / 10.);
        v["gpu_pct_source"] = json!("sysfs_gpu_busy_percent");
        v["gpu_pct_label"] = json!("Device GPU busy (%)");
    } else if let Some(pct) = v["gpu_process"]["busiest_engine_percent"].as_f64() {
        v["gpu_pct"] = json!(pct);
        v["gpu_pct_source"] = json!("proc_fdinfo_lts_gpu");
        v["gpu_pct_label"] = json!("lts-gpu busiest engine estimate (%), not device-wide busy");
    }
}
fn utilization() -> Value {
    static CACHE: std::sync::OnceLock<Mutex<UtilizationSample>> = std::sync::OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(UtilizationSample::default()))
        .lock()
        .unwrap();
    let at = std::time::Instant::now();
    if cache
        .at
        .is_some_and(|last| at.duration_since(last).as_secs_f64() < 1.0)
    {
        return cache.output.clone();
    }
    let ticks = cpu_ticks();
    let cpu = ticks.map(|(total, idle, _)| (total, idle));
    let (mut gpu, process_count) = intel_gpu_counters();
    let elapsed = cache.at.map(|last| at.duration_since(last).as_secs_f64());
    let mut out = json!({"cpu_pct":null,"cpu_sample_seconds":elapsed,"cpu_source":"proc_stat_delta","cpu_cores":ticks.map(|(_,_,cores)|cores)});
    if let (Some((total, idle)), Some((old_total, old_idle))) = (cpu, cache.cpu) {
        if let (Some(dt), Some(di)) = (total.checked_sub(old_total), idle.checked_sub(old_idle)) {
            if dt > 0 && di <= dt {
                out["cpu_pct"] = json!(((dt - di) as f64 / dt as f64 * 1000.).round() / 10.);
            }
        }
    }
    if let Some(usage) = elapsed.and_then(|seconds| gpu_usage(&mut gpu, &cache.gpu, seconds, process_count)) {
        out["gpu_process"] = usage;
    }
    cache.at = Some(at);
    cache.cpu = cpu;
    cache.gpu = gpu;
    cache.output = out.clone();
    out
}
fn file_freshness(path: &Path) -> Value {
    let age = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|d| d.as_secs());
    json!({"stale":age.is_none_or(|a|a>300),"age_seconds":age})
}
fn worker_cursors(v: &mut Value) {
    v["rust_workers"] = json!({});
    v["rust_worker_status"] = json!({});
    let root = env::var_os("LTS_WORKER_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("oma_work/lts-rust-20270102"));
    for (key, dir) in [("ram", "ram-state"), ("mixed", "mixed-state")] {
        let path = root.join(dir).join("sextic.json");
        if let Some(state) = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            v["rust_workers"][key] = json!({"epoch":state["epoch"].as_u64(),"f":state["f"].as_u64(),"max_f":state["max_f"].as_u64(),"window":state["window"].as_u64()});
            v["rust_worker_status"][key] = file_freshness(&path);
        }
    }
    for (key, dir) in [("cpu", "cpu-state"), ("gpu", "gpu-state")] {
        let path = root.join(dir).join("lease.json");
        let mut status = file_freshness(&path);
        let state = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(state) = state {
            let lease = &state["lease"];
            if lease.is_object() {
                let mut row = json!({});
                for name in ["start", "end"] {
                    if lease[name].as_u64().is_some() {
                        row[name] = lease[name].clone();
                    }
                }
                if state["next"].as_u64().is_some() {
                    row["next"] = state["next"].clone();
                }
                if lease["task"].as_str().is_some_and(valid_id) {
                    row["task"] = lease["task"].clone();
                }
                if lease["lease_id"].as_u64().is_some() {
                    row["id"] = lease["lease_id"].clone();
                }
                v["rust_workers"][key] = row;
            }
        } else {
            status["stale"] = json!(true);
        }
        v["rust_worker_status"][key] = status;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn load_averages() -> Vec<f64> {
    let mut loads = [0f64; 3];
    let count = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
    loads[..count.clamp(0, 3) as usize].to_vec()
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn load_averages() -> Vec<f64> {
    // Preserve the unavailable-sensor representation on platforms without getloadavg.
    Vec::new()
}
fn telemetry() -> Value {
    let mut v = json!({"host":hostname(),"ts":now(),"loadavg":load_averages(),"engines":{}});
    if let Ok(t) = fs::read_to_string("/proc/meminfo") {
        let mut mem = json!({});
        for l in t.lines() {
            let p: Vec<_> = l.split_whitespace().collect();
            if p.len() > 1 && ["MemTotal:", "MemAvailable:", "Buffers:", "Cached:"].contains(&p[0])
            {
                if let Ok(x) = p[1].parse::<f64>() {
                    mem[p[0].trim_end_matches(':')] = json!((x / 1048576. * 100.).round() / 100.);
                }
            }
        }
        v["mem_gib"] = mem;
    }
    let busy: Vec<f64> = glob::glob("/sys/class/drm/card*/device/gpu_busy_percent")
        .unwrap()
        .flatten()
        .filter_map(|p| fs::read_to_string(p).ok()?.trim().parse().ok())
        .collect();
    v.as_object_mut()
        .unwrap()
        .extend(utilization().as_object().unwrap().clone());
    add_gpu_percent(&mut v, &busy);
    let temp = glob::glob("/sys/class/thermal/thermal_zone*")
        .unwrap()
        .flatten()
        .filter(|path| {
            fs::read_to_string(path.join("type")).is_ok_and(|s| s.trim() == "x86_pkg_temp")
        })
        .filter_map(|path| {
            fs::read_to_string(path.join("temp"))
                .ok()?
                .trim()
                .parse::<u32>()
                .ok()
        })
        .max();
    v["package_celsius"] = json!(temp.map(|t| t as f64 / 1000.0));
    worker_cursors(&mut v);
    v["engine_status"] = json!({});
    for (key, path) in [
        ("nvme_prime", "oma_work/nvme_engine/nvme_hits.log"),
        ("ram_mitm", "oma_work/cpu_gpu_hunter/ram_hits.log"),
        ("gpu_cl", "oma_work/cpu_gpu_hunter/gpu_cl_hits.log"),
        ("lean_sweep", "oma_work/zero_token_sweep.log"),
    ] {
        let path = home().join(path);
        let status = file_freshness(&path);
        if status["stale"] == false {
            // Read only a bounded tail, even when old engine logs have grown large.
            if let Ok(mut file) = fs::File::open(&path) {
                use std::io::{Seek, SeekFrom};
                let len = file.metadata().map(|m| m.len()).unwrap_or(0);
                let _ = file.seek(SeekFrom::Start(len.saturating_sub(8192)));
                let mut bytes = vec![];
                if file.take(8192).read_to_end(&mut bytes).is_ok() {
                    v["engines"][key] =
                        json!(String::from_utf8_lossy(&bytes).lines().last().unwrap_or(""));
                }
            }
        }
        v["engine_status"][key] = status;
    }
    if let Ok(d) = fs::read_dir(home().join("oma_work/zero_token_solved")) {
        v["zero_token_solved_count"] = json!(d
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "lean"))
            .count());
    }
    v
}
struct Hub {
    dir: PathBuf,
    secret: String,
    economics: Value,
    cursors: Value,
    issued: i64,
    peers: BTreeMap<String, Value>,
    hits: Vec<Value>,
    nodes: BTreeMap<String, Value>,
    pool: Vec<Value>,
    leases: BTreeMap<String, Value>,
    subs: Vec<Value>,
    ledger: Vec<Value>,
    head: String,
}
impl Hub {
    fn load(fee: i64) -> Self {
        let dir = PathBuf::from(
            env::var("IROH_HUB_DATA_DIR")
                .unwrap_or_else(|_| home().join("oma_work").to_string_lossy().into()),
        );
        fs::create_dir_all(&dir).expect("create hub data directory");
        let secret_path = PathBuf::from(env::var("IROH_COORDINATOR_SECRET_FILE").unwrap_or_else(
            |_| {
                home()
                    .join(".config/leftafewthingsout/coordinator_secret.txt")
                    .to_string_lossy()
                    .into()
            },
        ));
        let mut secret = env::var("IROH_COORDINATOR_SECRET")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if secret.is_empty() {
            secret = fs::read_to_string(&secret_path)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if secret.is_empty() {
                secret = token(32);
                if let Some(p) = secret_path.parent() {
                    fs::create_dir_all(p).expect("secret directory");
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&secret_path)
                        .expect("secret file");
                    writeln!(file, "{secret}").expect("write secret");
                }
            }
        }
        Self::load_from(dir, secret, fee)
    }
    /// Everything after the data directory and the coordinator secret are known. Tests call
    /// this directly so they touch neither the environment nor the real data directory.
    fn load_from(dir: PathBuf, secret: String, fee: i64) -> Self {
        let saved: Value = serde_json::from_str(
            &fs::read_to_string(dir.join("iroh_work_leases.json")).unwrap_or_default(),
        )
        .unwrap_or(json!({}));
        let mut cursors = json!({"oeis-a000215":60_000_000_001i64,"oeis-a085053":60_000_000_000i64,"euler-sextic-f":30_000});
        if let Some(m) = saved["cursors"].as_object() {
            for (k, v) in m {
                cursors[k] = v.clone();
            }
        }
        let nodes = serde_json::from_str(
            &fs::read_to_string(dir.join("public_nodes.json")).unwrap_or_default(),
        )
        .unwrap_or_default();
        let pool = lines(&dir.join("public_problem_queue.jsonl"))
            .into_iter()
            .filter(|v| v["id"].is_string())
            .collect();
        let ledger: Vec<_> = lines(&dir.join("public_ledger.jsonl"))
            .into_iter()
            .filter(|v| v["entry_hash"].is_string())
            .collect();
        let head = ledger
            .last()
            .map(|v| s(v, "entry_hash"))
            .unwrap_or("0".repeat(64));
        let mut subs: Vec<Value> = vec![];
        for v in lines(&dir.join("public_submissions.jsonl")) {
            if v["submission_id"].is_string() {
                if let Some(i) = subs
                    .iter()
                    .position(|x| x["submission_id"] == v["submission_id"])
                {
                    subs[i] = v;
                } else {
                    subs.push(v);
                }
            }
        }
        // The ledger is authoritative after a settlement commit. Rebuild the
        // submission cache after a crash between the two durable file updates.
        for event in &ledger {
            if event["event"] != "proof_settled" { continue; }
            let payload = &event["payload"];
            let pos = subs.iter().position(|v| v["submission_id"] == payload["submission_id"]);
            let sub = if let Some(i) = pos { &mut subs[i] } else {
                subs.push(payload.clone());
                subs.last_mut().unwrap()
            };
            for key in ["status", "gross_points", "protocol_fee_bps", "protocol_fee_points",
                "net_contributor_credit", "lts_receipt_seq", "fee_recipient", "feedback"] {
                if let Some(value) = payload.get(key) { sub[key] = value.clone(); }
            }
            sub["settled_at"] = payload.get("settled_at").unwrap_or(&event["ts"]).clone();
        }
        let hits = lines(&dir.join("iroh_cluster_hits.jsonl"));
        let ts_now = now();
        let mut leases: BTreeMap<String, Value> = serde_json::from_str(
            &fs::read_to_string(dir.join("public_leases.json")).unwrap_or_default(),
        )
        .unwrap_or_default();
        leases.retain(|_, v| n(v, "expires_at", 0) > ts_now);
        Self {
            dir,
            secret,
            economics: json!({"epoch":"genesis-v1","current_fee_bps":fee.clamp(0,2500),"steady_fee_bps":DEFAULT_FEE_BPS,"planned_steady_fee_bps":DEFAULT_FEE_BPS,"fee_denomination":"liquid_points_credit","fee_recipient":fee_recipient(),"settlement_model":"sha256-hash-chained-proof-of-useful-math","coordinator_handle":FEE_RECIPIENT_HANDLE}),
            cursors,
            issued: n(&saved, "leases_issued", 0),
            nodes,
            pool,
            ledger,
            head,
            subs,
            peers: BTreeMap::new(),
            hits,
            leases,
        }
    }
    fn save_nodes(&self) {
        atomic(
            &self.dir.join("public_nodes.json"),
            &serde_json::to_string(&self.nodes).unwrap(),
        );
    }
    fn save_leases(&self) -> std::io::Result<()> {
        persist(
            &self.dir.join("public_leases.json"),
            &serde_json::to_string(&self.leases).unwrap(),
        )
    }
    fn event(&mut self, event: &str, payload: Value) -> Value {
        let mut v = json!({"index":self.ledger.len(),"ts":now(),"event":event,"prev_hash":self.head,"payload":payload});
        self.head = sha(&canonical(&v));
        v["entry_hash"] = json!(self.head);
        append(&self.dir.join("public_ledger.jsonl"), &v);
        self.ledger.push(v.clone());
        v
    }
    fn persist_records(&self, name: &str, records: &[Value]) -> std::io::Result<()> {
        let body: String = records.iter().map(|v| format!("{}\n", canonical(v))).collect();
        persist(&self.dir.join(name), &body)
    }
    /// Atomically replace the authoritative ledger before updating submission state.
    /// A directory-fsync error can happen after rename; adopt that on-disk event
    /// in memory, but return an error so only a subsequent durable retry succeeds.
    fn settlement_event(&mut self, payload: Value) -> std::io::Result<Value> {
        let mut event = json!({"index":self.ledger.len(),"ts":now(),"event":"proof_settled","prev_hash":self.head,"payload":payload});
        event["entry_hash"] = json!(sha(&canonical(&event)));
        let mut next = self.ledger.clone();
        next.push(event.clone());
        let result = self.persist_records("public_ledger.jsonl", &next);
        if result.is_ok() || lines(&self.dir.join("public_ledger.jsonl")) == next {
            self.head = s(&event, "entry_hash");
            self.ledger = next;
        }
        result.map(|()| event)
    }
    fn integrity(&self) -> Value {
        let mut prev = "0".repeat(64);
        for (i, e) in self.ledger.iter().enumerate() {
            let body = json!({"index":e["index"],"ts":e["ts"],"event":e["event"],"prev_hash":e["prev_hash"],"payload":e["payload"]});
            let expected = sha(&canonical(&body));
            if e["index"] != json!(i) || e["prev_hash"] != prev || e["entry_hash"] != expected {
                return json!({"valid":false,"broken_at":i,"length":self.ledger.len()});
            }
            prev = expected;
        }
        json!({"valid":true,"length":self.ledger.len(),"head_hash":prev})
    }
    /// One entry per submission: its latest `proof_settled` event, in ledger order. Sums over
    /// raw events would credit a submission once per copy — and hubs before the idempotent
    /// `/public/settle` appended the event again on every replay.
    fn settled_events(&self) -> Vec<&Value> {
        let mut latest: BTreeMap<String, usize> = BTreeMap::new();
        for (i, e) in self.ledger.iter().enumerate() {
            if e["event"] == "proof_settled" {
                latest.insert(s(&e["payload"], "submission_id"), i);
            }
        }
        let mut indices: Vec<usize> = latest.into_values().collect();
        indices.sort_unstable();
        indices.into_iter().map(|i| &self.ledger[i]).collect()
    }
    fn leaderboard(&self) -> Vec<Value> {
        let mut rows: BTreeMap<String, Value> = BTreeMap::new();
        for e in self.settled_events() {
            let p = &e["payload"];
            if p["status"] != "verified_submitted" {
                continue;
            }
            let handle = s(p, "handle");
            let r=rows.entry(handle.clone()).or_insert(json!({"handle":handle,"payout_address":p["payout_address"],"verified_proofs":0,"gross_liquid_points":0.0,"protocol_fee_points":0.0,"net_contributor_credit":0.0,"last_receipt_seq":null}));
            r["verified_proofs"] = json!(n(r, "verified_proofs", 0) + 1);
            for (dst, src) in [
                ("gross_liquid_points", "gross_points"),
                ("protocol_fee_points", "protocol_fee_points"),
                ("net_contributor_credit", "net_contributor_credit"),
            ] {
                r[dst] = json!(round(f(r, dst, 0.) + f(p, src, 0.)));
            }
            if !p["lts_receipt_seq"].is_null() {
                r["last_receipt_seq"] = p["lts_receipt_seq"].clone();
            }
            if !s(p, "payout_address").is_empty() {
                r["payout_address"] = p["payout_address"].clone();
            }
        }
        let mut out: Vec<_> = rows.into_values().collect();
        out.sort_by(|a, b| {
            f(b, "net_contributor_credit", 0.)
                .total_cmp(&f(a, "net_contributor_credit", 0.))
                .then(n(b, "verified_proofs", 0).cmp(&n(a, "verified_proofs", 0)))
                .then(s(a, "handle").cmp(&s(b, "handle")))
        });
        out
    }
    /// Fee share accrued to the coordinator account from every verified settlement.
    fn coordinator_totals(&self) -> Value {
        let (mut proofs, mut fee_pts) = (0i64, 0f64);
        for e in self.settled_events() {
            let p = &e["payload"];
            if p["status"] == "verified_submitted" {
                proofs += 1;
                fee_pts += f(p, "protocol_fee_points", 0.);
            }
        }
        let mut v = fee_recipient();
        v["verified_proofs"] = json!(proofs);
        v["protocol_fee_points"] = json!(round(fee_pts));
        v
    }
    fn auth(&mut self, d: &Value, bearer: &str) -> Option<Value> {
        let id = s(d, "node_id").trim().to_owned();
        let token = s(d, "node_token");
        let t = if token.trim().is_empty() {
            bearer.strip_prefix("Bearer ").unwrap_or("").trim()
        } else {
            token.trim()
        };
        if t.is_empty() {
            return None;
        }
        let node = self.nodes.get_mut(&id)?;
        if !eq(&s(node, "token_hash"), &sha(t)) {
            return None;
        }
        node["last_seen"] = json!(now());
        Some(node.clone())
    }
    fn handle(
        &mut self,
        method: &str,
        uri: &str,
        mut d: Value,
        secret: &str,
        bearer: &str,
    ) -> (u16, Value) {
        let url = url::Url::parse(&format!("http://localhost{uri}")).unwrap();
        let path = url.path();
        let qs: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        let auth = !secret.trim().is_empty() && eq(secret.trim(), &self.secret);
        let err = |code, msg: &str| (code, json!({"error":msg}));
        if method == "GET" {
            let live: BTreeMap<_, _> = self
                .peers
                .iter()
                .filter(|(_, v)| now() - n(v, "last_seen", 0) <= 300)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let pub_live: Vec<_> = self
                .nodes
                .values()
                .filter(|v| now() - n(v, "last_seen", 0) <= 900)
                .map(|v| {
                    let mut r = v.clone();
                    r.as_object_mut().unwrap().remove("token_hash");
                    r.as_object_mut().unwrap().remove("registered_at");
                    r
                })
                .collect();
            return match path {
                "/health" => (
                    200,
                    json!({"ok":true,"version":"3.1","transport":"iroh-quic-dumbpipe","security_boundary":"Zero-credential worker hub; public nodes bring their own LLM/compute and NEVER touch coordinator API keys or SSH submission keys.","credit_note":"Shared coordinator submissions credit @faddat on Left to Solve while the SHA-256 hash-chained Proof-of-Useful-Math ledger tracks exact per-contributor credit.","hub":telemetry(),"peers":live,"peers_online":live.len(),"stale_peers_pruned":self.peers.len()-live.len(),"public_nodes":pub_live,"public_nodes_online":pub_live.len(),"public_nodes_registered":self.nodes.len(),"public_queue_depth":self.pool.len(),"public_pending_verifications":self.subs.iter().filter(|s|s["status"]=="queued_for_verify").count(),"protocol_economics":self.economics,"ledger_length":self.ledger.len(),"ledger_head_sha256":self.head,"cursors":self.cursors,"leases_issued":self.issued,"hits_count":self.hits.len()}),
                ),
                "/hits" => (200, json!({"hits":self.hits})),
                "/public/info" => (
                    200,
                    json!({"ok":true,"protocol":"leftafewthingsout-public-node-v1","tier_model":{"public_node":"Bring your own LLM/CPU/GPU. Lease 26x-ROI pre-screened problems from us, prove locally with your own LLM, submit via our Lean 4.33.1 verification & sole-signer relay.","lasting_advantage":["0-token HTTP-HEAD 404-verified fresh compact open roots (no stale or escrowed traps)","Atomic disjoint problem leasing (zero wasted tokens on duplicate collisions)","Zero-setup Lean 4.33.1 + Mathlib remote verification & API relay","SHA-256 hash-chained Proof-of-Useful-Math credit receipts bound to your handle/pubkey"]},"economics":self.economics,"public_nodes_online":pub_live.len(),"public_nodes_registered":self.nodes.len(),"public_queue_depth":self.pool.len(),"ledger_length":self.ledger.len(),"ledger_head_sha256":self.head,"top_contributors":self.leaderboard().into_iter().take(10).collect::<Vec<_>>()}),
                ),
                "/public/leaderboard" => (
                    200,
                    json!({"ok":true,"economics":self.economics,"coordinator":self.coordinator_totals(),"ledger_length":self.ledger.len(),"ledger_head_sha256":self.head,"leaderboard":self.leaderboard()}),
                ),
                "/public/ledger" => {
                    let limit = qs
                        .get("limit")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(50)
                        .clamp(1, 500);
                    let mut v = json!({"ok":true,"ledger_length":self.ledger.len(),"ledger_head_sha256":self.head,"entries":self.ledger[self.ledger.len().saturating_sub(limit)..]});
                    if qs
                        .get("verify")
                        .is_some_and(|x| ["1", "true", "yes"].contains(&x.as_str()))
                    {
                        v["integrity"] = self.integrity();
                    }
                    (200, v)
                }
                "/public/submissions" => {
                    let code = qs
                        .get("include_code")
                        .is_some_and(|x| ["1", "true"].contains(&x.as_str()));
                    if code && !auth {
                        return err(403, "coordinator_secret_required_for_code");
                    }
                    let filter = qs.get("status").map(|x| x.trim()).unwrap_or("");
                    let mut subs: Vec<_> = self
                        .subs
                        .iter()
                        .filter(|s| filter.is_empty() || s["status"] == filter)
                        .cloned()
                        .collect();
                    if subs.len() > 100 {
                        subs.drain(..subs.len() - 100);
                    }
                    if !code {
                        for s in &mut subs {
                            s.as_object_mut().unwrap().remove("lean_code");
                        }
                    }
                    (
                        200,
                        json!({"ok":true,"count":subs.len(),"submissions":subs}),
                    )
                }
                _ if path.starts_with("/public/node/") => {
                    let id = path.trim_start_matches("/public/node/").trim();
                    let Some(node) = self.nodes.get(id) else {
                        return err(404, "public_node_not_found");
                    };
                    let mut r = node.clone();
                    for k in ["token_hash", "registered_at", "tier", "capabilities"] {
                        r.as_object_mut().unwrap().remove(k);
                    }
                    let subs: Vec<_> = self
                        .subs
                        .iter()
                        .filter(|v| v["node_id"] == id)
                        .map(|v| {
                            let mut out = json!({});
                            for k in [
                                "submission_id",
                                "problem_id",
                                "status",
                                "submitted_at",
                                "settled_at",
                                "gross_points",
                                "protocol_fee_points",
                                "net_contributor_credit",
                                "lts_receipt_seq",
                            ] {
                                out[k] = v[k].clone();
                            }
                            out["feedback"] = json!(s(v, "feedback"));
                            out
                        })
                        .collect();
                    (
                        200,
                        json!({"ok":true,"node":r,"submissions":subs[subs.len().saturating_sub(30)..]}),
                    )
                }
                _ => err(404, "not_found"),
            };
        }
        if method != "POST" {
            return err(405, "method_not_allowed");
        }
        match path {
            "/heartbeat" => {
                let peer = cut(d["peer"].as_str().unwrap_or("unknown"), 64);
                d["last_seen"] = json!(now());
                if d["tier"].is_null() {
                    d["tier"] = json!("private");
                }
                self.peers.insert(peer.clone(), d);
                (
                    200,
                    json!({"ok":true,"peer":peer,"peers_online":self.peers.values().filter(|v|now()-n(v,"last_seen",0)<=300).count()}),
                )
            }
            "/work/lease" => {
                let task = d["task"].as_str().unwrap_or("oeis-a085053");
                if self.cursors[task].is_null() {
                    return err(400, &format!("unknown_task:{task}"));
                }
                let span = n(&d, "span", 10_000_000).clamp(1000, 500_000_000);
                let mut start = n(&self.cursors, task, 0);
                if task == "oeis-a000215" {
                    start |= 1;
                }
                let end = start + span * if task == "oeis-a000215" { 2 } else { 1 };
                let prev_cursor = self.cursors[task].clone();
                let prev_issued = self.issued;
                self.cursors[task] = json!(end);
                self.issued += 1;
                if let Err(error) = persist(
                    &self.dir.join("iroh_work_leases.json"),
                    &json!({"cursors":self.cursors,"leases_issued":self.issued}).to_string(),
                ) {
                    self.cursors[task] = prev_cursor;
                    self.issued = prev_issued;
                    eprintln!("Lease persistence failure: {error}");
                    return err(503, "lease_storage_unavailable");
                }
                (
                    200,
                    json!({"ok":true,"lease_id":self.issued,"peer":cut(d["peer"].as_str().unwrap_or("unknown"),64),"task":task,"start":start,"end":end,"span":span}),
                )
            }
            "/hit" => {
                d["received_at"] = json!(now());
                append(&self.dir.join("iroh_cluster_hits.jsonl"), &d);
                self.hits.push(d);
                (200, json!({"ok":true,"recorded":self.hits.len()}))
            }
            "/public/register" => {
                let handle = s(&d, "handle").trim().to_owned();
                if !regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{1,47}$")
                    .unwrap()
                    .is_match(&handle)
                {
                    return err(400, "invalid_handle_use_alphanumeric_2_to_48_chars");
                }
                let payout = cut(s(&d, "payout_address").trim(), 128);
                let provider = cut(d["llm_provider"].as_str().unwrap_or("byo-llm").trim(), 64);
                let caps = d["capabilities"]
                    .as_array()
                    .cloned()
                    .unwrap_or(vec![json!("byo-llm")])
                    .iter()
                    .take(12)
                    .map(|v| json!(cut(v.as_str().unwrap_or(""), 32)))
                    .collect::<Vec<_>>();
                let id = format!("pub_{}", token(6));
                let raw = format!("lafto_{}", token(20));
                self.nodes.insert(id.clone(),json!({"node_id":id,"handle":handle,"payout_address":payout,"tier":"public","llm_provider":provider,"capabilities":caps,"token_hash":sha(&raw),"registered_at":now(),"last_seen":now(),"leases_count":0,"submissions_count":0}));
                self.save_nodes();
                let e=self.event("public_node_registered",json!({"node_id":id,"handle":handle,"payout_address":payout,"llm_provider":provider}));
                (
                    200,
                    json!({"ok":true,"node_id":id,"node_token":raw,"tier":"public","handle":handle,"payout_address":payout,"economics":self.economics,"ledger_index":e["index"],"entry_hash":e["entry_hash"],"notice":"Save your node_token locally. Bring your own LLM/compute; proofs are verified in Lean 4 & relayed via our coordinator with hash-chained Proof-of-Useful-Math receipts."}),
                )
            }
            "/public/lease" => {
                let Some(node) = self.auth(&d, bearer) else {
                    return err(401, "invalid_or_missing_public_node_token");
                };
                let ttl = n(&d, "ttl_sec", 900).clamp(120, 3600);
                let ts = now();
                self.leases.retain(|_, v| n(v, "expires_at", 0) > ts);
                let used: HashSet<_> = self
                    .subs
                    .iter()
                    .filter(|v| {
                        v["status"] == "queued_for_verify" || v["status"] == "verified_submitted"
                    })
                    .map(|v| s(v, "problem_id"))
                    .collect();
                let item = self
                    .pool
                    .iter()
                    .find(|v| {
                        !s(v, "id").is_empty()
                            && !used.contains(&s(v, "id"))
                            && !self.leases.contains_key(&s(v, "id"))
                    })
                    .cloned();
                let Some(item) = item else {
                    return (
                        200,
                        json!({"ok":false,"error":"no_unleased_problems_available","hint":"Coordinator refills the 404-verified fresh root queue every 15 minutes; retry shortly or request /work/lease for 0-token numerical compute."}),
                    );
                };
                let item_id = s(&item, "id");
                self.leases.insert(item_id.clone(),json!({"node_id":node["node_id"],"handle":node["handle"],"leased_at":ts,"expires_at":ts+ttl}));
                if let Err(error) = self.save_leases() {
                    self.leases.remove(&item_id);
                    eprintln!("Public lease persistence failure: {error}");
                    return err(503, "lease_storage_unavailable");
                }
                let rec = self.nodes.get_mut(&s(&node, "node_id")).unwrap();
                rec["leases_count"] = json!(n(rec, "leases_count", 0) + 1);
                self.save_nodes();
                (
                    200,
                    json!({"ok":true,"node_id":node["node_id"],"handle":node["handle"],"problem":item,"statement_raw_url":format!("https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/{}.lean",s(&item,"id")),"expires_at":ts+ttl,"ttl_sec":ttl,"economics":self.economics}),
                )
            }
            "/public/submit" => {
                let Some(node) = self.auth(&d, bearer) else {
                    return err(401, "invalid_or_missing_public_node_token");
                };
                let pid = s(&d, "problem_id").trim().to_owned();
                let code = s(&d, "lean_code");
                let mut error = None;
                if !valid_id(&pid) {
                    error = Some("invalid_problem_id");
                } else if code.trim().chars().count() < 16 {
                    error = Some("empty_or_too_short_lean_code");
                } else if code.len() > 262144 {
                    error = Some("lean_code_exceeds_256kib");
                } else {
                    for (p, e) in [
                        (r"\bsorry\b", "forbidden_sorry"),
                        (r"\badmit\b", "forbidden_admit"),
                        (r"(?m)^\s*axiom\s+", "forbidden_axiom"),
                        (r"\bnative_decide\b", "forbidden_native_decide"),
                        (r"(?m)^\s*#eval\b", "forbidden_eval"),
                    ] {
                        if regex::Regex::new(p).unwrap().is_match(&code) {
                            error = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = error {
                    return (400, json!({"ok":false,"error":e}));
                }
                let hash = sha(&code);
                if let Some(v) = self
                    .subs
                    .iter()
                    .find(|v| v["problem_id"] == pid && v["proof_sha256"] == hash)
                {
                    return (
                        409,
                        json!({"ok":false,"error":"duplicate_proof_already_submitted","existing_submission_id":v["submission_id"]}),
                    );
                }
                let pts = self
                    .pool
                    .iter()
                    .find(|v| v["id"] == pid)
                    .map(|v| n(v, "liquid_points", 46))
                    .unwrap_or(46);
                let id = format!("sub_{}", token(8));
                let fee = self.economics["current_fee_bps"].clone();
                let sub = json!({"submission_id":id,"node_id":node["node_id"],"handle":node["handle"],"payout_address":node["payout_address"],"problem_id":pid,"repo_path":format!("proofs/{pid}.lean"),"proof_sha256":hash,"llm_model":cut(d["llm_model"].as_str().unwrap_or(node["llm_provider"].as_str().unwrap_or("byo-llm")),64),"estimated_liquid_points":pts,"protocol_fee_bps":fee,"status":"queued_for_verify","submitted_at":now(),"lean_code":code});
                append(&self.dir.join("public_submissions.jsonl"), &sub);
                self.subs.push(sub);
                let rec = self.nodes.get_mut(&s(&node, "node_id")).unwrap();
                rec["submissions_count"] = json!(n(rec, "submissions_count", 0) + 1);
                self.save_nodes();
                let e=self.event("proof_submitted",json!({"submission_id":id,"node_id":node["node_id"],"handle":node["handle"],"payout_address":node["payout_address"],"problem_id":pid,"proof_sha256":hash,"protocol_fee_bps":fee}));
                (
                    200,
                    json!({"ok":true,"submission_id":id,"problem_id":pid,"proof_sha256":hash,"status":"queued_for_verify","protocol_fee_bps":fee,"estimated_liquid_points":pts,"ledger_index":e["index"],"entry_hash":e["entry_hash"]}),
                )
            }
            "/public/settle" => {
                if !auth {
                    return err(403, "coordinator_secret_required");
                }
                let id = s(&d, "submission_id").trim().to_owned();
                let status = s(&d, "status").trim().to_owned();
                if !["verified_submitted", "rejected"].contains(&status.as_str()) {
                    return err(400, "invalid_settlement_status");
                }
                let Some(sub_index) = self.subs.iter().position(|v| v["submission_id"] == id) else {
                    return err(404, "submission_not_found");
                };
                let mut sub = self.subs[sub_index].clone();
                // Include a commit adopted after a rename/directory-sync error.
                let existing = self.ledger.iter().rev().find(|e| e["event"] == "proof_settled" && e["payload"]["submission_id"] == id).cloned();
                if let Some(event) = &existing {
                    for (key, value) in event["payload"].as_object().unwrap() {
                        sub[key] = value.clone();
                    }
                    sub["settled_at"] = event["payload"].get("settled_at").unwrap_or(&event["ts"]).clone();
                }
                let gross = if status == "verified_submitted" {
                    f(&d, "liquid_points", f(&sub, "estimated_liquid_points", 0.))
                } else {
                    0.
                };
                let fee = n(
                    &d,
                    "protocol_fee_bps",
                    n(
                        &sub,
                        "protocol_fee_bps",
                        n(&self.economics, "current_fee_bps", 0),
                    ),
                );
                let fee_pts = round(gross * fee as f64 / 10000.);
                let net = round(gross - fee_pts);
                // A settlement is final. The same request again (a retry after a lost answer)
                // is answered from the ledger; anything else for a settled submission is a
                // conflict. Neither may append a second `proof_settled` event, which would
                // credit the contributor and the coordinator fee a second time.
                if !sub["settled_at"].is_null() {
                    let recorded = json!({"status":sub["status"],"settled_at":sub["settled_at"],"gross_points":sub["gross_points"],"protocol_fee_bps":sub["protocol_fee_bps"],"protocol_fee_points":sub["protocol_fee_points"],"net_contributor_credit":sub["net_contributor_credit"],"lts_receipt_seq":sub["lts_receipt_seq"]});
                    let same = sub["status"] == json!(status)
                        && f(&sub, "gross_points", 0.) == gross
                        && n(&sub, "protocol_fee_bps", 0) == fee
                        && f(&sub, "protocol_fee_points", 0.) == fee_pts
                        && f(&sub, "net_contributor_credit", 0.) == net
                        && sub["lts_receipt_seq"] == d["lts_receipt_seq"];
                    if !same {
                        return (409, json!({"ok":false,"error":"submission_already_settled","recorded":recorded}));
                    }
                    // A legacy submission-only write is recoverable below. Never
                    // acknowledge an idempotent replay without a durable ledger event.
                    if let Some(event) = &existing {
                        self.subs[sub_index] = sub.clone();
                        if self.persist_records("public_ledger.jsonl", &self.ledger).is_err()
                            || self.persist_records("public_submissions.jsonl", &self.subs).is_err() {
                            return err(503, "settlement_storage_unavailable");
                        }
                        return (200, json!({"ok":true,"submission_id":id,"status":status,"gross_points":gross,"protocol_fee_bps":fee,"protocol_fee_points":fee_pts,"net_contributor_credit":net,"fee_recipient":sub["fee_recipient"],"ledger_index":event["index"],"entry_hash":event["entry_hash"],"idempotent_replay":true}));
                    }
                }
                let was_settled = !sub["settled_at"].is_null();
                sub["status"] = json!(status);
                if !was_settled { sub["settled_at"] = json!(now()); }
                sub["gross_points"] = json!(gross);
                sub["protocol_fee_bps"] = json!(fee);
                sub["protocol_fee_points"] = json!(fee_pts);
                sub["net_contributor_credit"] = json!(net);
                if sub["fee_recipient"].is_null() { sub["fee_recipient"] = fee_recipient(); }
                sub["lts_receipt_seq"] = d["lts_receipt_seq"].clone();
                sub["feedback"] = json!(cut(&s(&d, "feedback"), 2000));
                let mut payload = json!({});
                for k in [
                    "submission_id",
                    "node_id",
                    "handle",
                    "payout_address",
                    "problem_id",
                    "proof_sha256",
                    "status",
                    "lts_receipt_seq",
                    "gross_points",
                    "protocol_fee_bps",
                    "protocol_fee_points",
                    "net_contributor_credit",
                    "fee_recipient",
                    "settled_at",
                    "feedback",
                ] {
                    payload[k] = sub[k].clone();
                }
                let e = match self.settlement_event(payload) {
                    Ok(event) => event,
                    Err(_) => return err(503, "settlement_storage_unavailable"),
                };
                self.subs[sub_index] = sub.clone();
                if status == "rejected" { self.leases.remove(&s(&sub, "problem_id")); }
                if self.persist_records("public_submissions.jsonl", &self.subs).is_err() {
                    return err(503, "settlement_storage_unavailable");
                }
                (
                    200,
                    json!({"ok":true,"submission_id":id,"status":status,"gross_points":gross,"protocol_fee_bps":fee,"protocol_fee_points":fee_pts,"net_contributor_credit":net,"fee_recipient":sub["fee_recipient"],"ledger_index":e["index"],"entry_hash":e["entry_hash"]}),
                )
            }
            "/public/queue/sync" => {
                if !auth {
                    return err(403, "coordinator_secret_required");
                }
                let empty = vec![];
                let items = if d.get("problems").is_none() {
                    &empty
                } else if let Some(a) = d["problems"].as_array() {
                    a
                } else {
                    return err(400, "problems_must_be_list");
                };
                let mut seen = HashSet::new();
                self.pool=items.iter().filter_map(|v|{let id=s(v,"id").trim().to_owned();if !valid_id(&id)||!seen.insert(id.clone()){return None;}Some(json!({"id":id,"liquid_points":n(v,"liquid_points",46),"code_lines":n(v,"code_lines",0),"commit_date":s(v,"commit_date")}))}).collect();
                atomic(
                    &self.dir.join("public_problem_queue.jsonl"),
                    &self
                        .pool
                        .iter()
                        .map(|v| format!("{}\n", canonical(v)))
                        .collect::<String>(),
                );
                (200, json!({"ok":true,"synced":self.pool.len()}))
            }
            _ => err(404, "not_found"),
        }
    }
}
fn valid_id(id: &str) -> bool {
    regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{1,95}$")
        .unwrap()
        .is_match(id)
}
fn respond(req: Request, code: u16, value: Value) {
    let body = if code == 204 {
        String::new()
    } else {
        serde_json::to_string_pretty(&value).unwrap()
    };
    let mut response = Response::from_string(body).with_status_code(StatusCode(code));
    for (k, v) in [
        ("Content-Type", "application/json"),
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
        (
            "Access-Control-Allow-Headers",
            "Content-Type, Authorization, X-Coordinator-Secret",
        ),
    ] {
        response.add_header(Header::from_bytes(k, v).unwrap());
    }
    let _ = req.respond(response);
}
fn serve(mut req: Request, hub: Arc<Mutex<Hub>>) {
    let method = req.method().as_str().to_owned();
    if method == "OPTIONS" {
        respond(req, 204, Value::Null);
        return;
    }
    let uri = req.url().to_owned();
    let header = |key: &str| {
        req.headers()
            .iter()
            .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(key))
            .map(|h| h.value.as_str().to_owned())
            .unwrap_or_default()
    };
    let secret = header("X-Coordinator-Secret");
    let bearer = header("Authorization");
    let mut d = json!({});
    if method == "POST" {
        let mut body = Vec::new();
        if req
            .as_reader()
            .take(2_000_001)
            .read_to_end(&mut body)
            .is_err()
            || body.len() > 2_000_000
        {
            respond(req, 413, json!({"error":"request_body_too_large"}));
            return;
        }
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) if v.is_object() => d = v,
            _ => {
                respond(req, 400, json!({"error":"invalid_json"}));
                return;
            }
        }
    }
    let (code, value) = hub
        .lock()
        .unwrap()
        .handle(&method, &uri, d, &secret, &bearer);
    respond(req, code, value);
}
fn main() {
    let mut bind = "127.0.0.1".to_owned();
    let mut port = 7420u16;
    let mut fee = DEFAULT_FEE_BPS;
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--bind" => bind = args.next().expect("--bind value"),
            "--port" => {
                port = args
                    .next()
                    .expect("--port value")
                    .parse()
                    .expect("valid port")
            }
            "--fee-bps" => {
                fee = args
                    .next()
                    .expect("--fee-bps value")
                    .parse()
                    .expect("valid fee")
            }
            "-h" | "--help" => {
                println!("iroh-cluster-hub [--bind 127.0.0.1] [--port 7420] [--fee-bps {DEFAULT_FEE_BPS}]  (default: 10% of verified points to {FEE_RECIPIENT_HANDLE})");
                return;
            }
            _ => panic!("unknown option: {a}"),
        }
    }
    let state = Hub::load(fee);
    let server = Server::http(format!("{bind}:{port}")).expect("bind hub");
    println!(
        "IROH_CLUSTER_HUB_V3_LISTENING | {bind}:{port} | fee_bps={} | queue={} | ledger={}",
        state.economics["current_fee_bps"],
        state.pool.len(),
        state.ledger.len()
    );
    let hub = Arc::new(Mutex::new(state));
    for req in server.incoming_requests() {
        let hub = hub.clone();
        std::thread::spawn(move || serve(req, hub));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_telemetry_preserves_missing_load_samples() {
        assert!(!hostname().is_empty());
        let loads = load_averages();
        assert!(loads.len() <= 3);
        #[cfg(windows)]
        assert!(loads.is_empty());
    }

    /// A hub with its own empty data directory and a known coordinator secret.
    fn test_hub(tag: &str) -> Hub {
        let dir = std::env::temp_dir().join(format!("iroh-cluster-hub-test-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Hub::load_from(dir, "test-secret".into(), DEFAULT_FEE_BPS)
    }

    /// Register a node, lease `prob-1` from the coordinator's queue and submit a proof; the id.
    fn submitted(hub: &mut Hub) -> String {
        let reg = hub.handle("POST", "/public/register", json!({"handle":"tester"}), "", "");
        assert_eq!(reg.0, 200, "{reg:?}");
        let creds = json!({"node_id":s(&reg.1, "node_id"),"node_token":s(&reg.1, "node_token")});
        let sync = hub.handle("POST", "/public/queue/sync", json!({"problems":[{"id":"prob-1","liquid_points":46}]}), "test-secret", "");
        assert_eq!(sync.0, 200, "{sync:?}");
        let lease = hub.handle("POST", "/public/lease", creds.clone(), "", "");
        assert_eq!(lease.1["problem"]["id"], json!("prob-1"), "{lease:?}");
        let mut body = creds.clone();
        for (k, v) in [("problem_id", json!("prob-1")), ("llm_model", json!("m")), ("lean_code", json!("theorem t : True := by trivial"))] {
            body[k] = v;
        }
        let sub = hub.handle("POST", "/public/submit", body, "", "");
        assert_eq!(sub.0, 200, "{sub:?}");
        s(&sub.1, "submission_id")
    }

    fn settle_body(id: &str, points: f64, receipt: i64) -> Value {
        json!({"submission_id":id,"status":"verified_submitted","liquid_points":points,"lts_receipt_seq":receipt})
    }

    #[test]
    fn settling_the_same_submission_twice_credits_it_once() {
        let mut hub = test_hub("replay");
        let id = submitted(&mut hub);
        let first = hub.handle("POST", "/public/settle", settle_body(&id, 46.0, 7), "test-secret", "");
        assert_eq!(first.0, 200, "{first:?}");
        assert_eq!(first.1["protocol_fee_points"], json!(4.6));
        // A retried request after a lost answer is answered from the ledger, not credited again.
        let replay = hub.handle("POST", "/public/settle", settle_body(&id, 46.0, 7), "test-secret", "");
        assert_eq!(replay.0, 200, "{replay:?}");
        assert_eq!(replay.1["idempotent_replay"], json!(true));
        assert_eq!(replay.1["ledger_index"], first.1["ledger_index"]);
        assert_eq!(replay.1["entry_hash"], first.1["entry_hash"]);
        // Anything else for a settled submission is a conflict that changes nothing.
        for other in [settle_body(&id, 50.0, 7), settle_body(&id, 46.0, 8), json!({"submission_id":id,"status":"rejected"})] {
            let conflict = hub.handle("POST", "/public/settle", other, "test-secret", "");
            assert_eq!(conflict.0, 409, "{conflict:?}");
            assert_eq!(conflict.1["error"], json!("submission_already_settled"));
            assert_eq!(conflict.1["recorded"]["protocol_fee_points"], json!(4.6));
        }

        let events: Vec<_> = hub.ledger.iter().filter(|e| e["event"] == "proof_settled").collect();
        assert_eq!(events.len(), 1, "exactly one ledger event per settlement");
        let coordinator = hub.coordinator_totals();
        assert_eq!((coordinator["verified_proofs"].clone(), coordinator["protocol_fee_points"].clone()), (json!(1), json!(4.6)));
        let rows = hub.leaderboard();
        assert_eq!((rows[0]["verified_proofs"].clone(), rows[0]["net_contributor_credit"].clone()), (json!(1), json!(41.4)));
        assert_eq!(hub.integrity()["valid"], json!(true));
        // Still the coordinator's secret that settles.
        assert_eq!(hub.handle("POST", "/public/settle", settle_body(&id, 46.0, 7), "", "").0, 403);
    }

    /// Ledgers written before `/public/settle` was idempotent may hold the same settlement more
    /// than once. Sums count each submission once (its latest event), so those stop
    /// double-crediting without rewriting history.
    #[test]
    fn aggregates_count_each_submission_once_even_when_the_ledger_repeats_it() {
        let mut hub = test_hub("legacy");
        let event = |id: &str| {
            json!({"submission_id":id,"node_id":"pub_1","handle":"tester","payout_address":"","problem_id":"prob-1","proof_sha256":"x","status":"verified_submitted","lts_receipt_seq":1,"gross_points":46.0,"protocol_fee_bps":1000,"protocol_fee_points":4.6,"net_contributor_credit":41.4,"fee_recipient":fee_recipient()})
        };
        hub.event("proof_settled", event("sub_a"));
        hub.event("proof_settled", event("sub_a"));
        hub.event("proof_settled", event("sub_b"));
        hub.event("proof_settled", event("sub_b"));
        hub.event("proof_settled", event("sub_b"));
        let coordinator = hub.coordinator_totals();
        assert_eq!((coordinator["verified_proofs"].clone(), coordinator["protocol_fee_points"].clone()), (json!(2), json!(9.2)));
        let rows = hub.leaderboard();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0]["verified_proofs"].clone(), rows[0]["net_contributor_credit"].clone()), (json!(2), json!(82.8)));
        assert_eq!(hub.settled_events().len(), 2);
    }

    fn restart(hub: &Hub) -> Hub {
        Hub::load_from(hub.dir.clone(), "test-secret".into(), DEFAULT_FEE_BPS)
    }

    #[test]
    fn settlement_survives_restart_and_preserves_recorded_recipient() {
        let mut hub = test_hub("restart");
        let id = submitted(&mut hub);
        let first = hub.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "");
        assert_eq!(first.0, 200);
        let mut loaded = restart(&hub);
        let replay = loaded.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "");
        assert_eq!(replay.0, 200);
        assert_eq!(replay.1["entry_hash"], first.1["entry_hash"]);
        assert_eq!(replay.1["fee_recipient"], first.1["fee_recipient"]);
        assert_eq!(loaded.settled_events().len(), 1);
        assert_eq!(loaded.integrity()["valid"], true);
    }

    #[test]
    fn failed_ledger_write_never_marks_submission_settled() {
        let mut hub = test_hub("ledger-failure");
        let id = submitted(&mut hub);
        let ledger_before = hub.ledger.clone();
        // Force the atomic write's temporary-file open to fail, preserving ledger.
        let blocked = hub.dir.join(format!("public_ledger.tmp.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let failed = hub.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "");
        assert_eq!(failed.0, 503);
        assert_eq!(hub.ledger, ledger_before);
        assert!(hub.subs[0]["settled_at"].is_null());
        let mut loaded = restart(&hub);
        assert!(loaded.subs[0]["settled_at"].is_null());
        fs::remove_dir(&blocked).unwrap();
        assert_eq!(loaded.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "").0, 200);
        assert_eq!(loaded.settled_events().len(), 1);
    }

    #[test]
    fn ledger_commit_recovers_after_submission_write_failure_and_restart() {
        let mut hub = test_hub("cache-failure");
        let id = submitted(&mut hub);
        let blocked = hub.dir.join(format!("public_submissions.tmp.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let failed = hub.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "");
        assert_eq!(failed.0, 503);
        assert_eq!(hub.settled_events().len(), 1);
        assert_eq!(lines(&hub.dir.join("public_submissions.jsonl"))[0]["status"], "queued_for_verify");
        // Simulates process death after the durable ledger, before its cache.
        let mut loaded = restart(&hub);
        assert_eq!(loaded.subs[0]["status"], "verified_submitted");
        assert_eq!(loaded.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "").0, 503);
        fs::remove_dir(&blocked).unwrap();
        let replay = loaded.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "");
        assert_eq!(replay.0, 200);
        assert_eq!(replay.1["idempotent_replay"], true);
        assert_eq!(loaded.settled_events().len(), 1);
        assert_eq!(restart(&loaded).coordinator_totals()["protocol_fee_points"], json!(4.6));
        assert_eq!(loaded.integrity()["valid"], true);
    }

    #[test]
    fn legacy_submission_only_settlement_can_repair_missing_ledger() {
        let mut hub = test_hub("legacy-interrupted");
        let id = submitted(&mut hub);
        let before = hub.ledger.clone();
        assert_eq!(hub.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "").0, 200);
        // Older hubs wrote the submission first. Model that interrupted state.
        hub.persist_records("public_ledger.jsonl", &before).unwrap();
        let mut loaded = restart(&hub);
        assert!(!loaded.subs[0]["settled_at"].is_null());
        assert_eq!(loaded.settled_events().len(), 0);
        let repaired = loaded.handle("POST", "/public/settle", settle_body(&id, 46., 7), "test-secret", "");
        assert_eq!(repaired.0, 200);
        assert!(repaired.1["entry_hash"].is_string());
        assert!(repaired.1["ledger_index"].is_u64());
        assert_eq!(restart(&loaded).settled_events().len(), 1);
        assert_eq!(loaded.integrity()["valid"], true);
    }


    fn gpu_fixture(driver: &str, counters: &str, owner: &str) -> BTreeMap<String, GpuCounter> {
        parse_intel_fdinfo(&format!("drm-driver: {driver}\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 9\n{counters}"), owner)
    }

    #[test]
    fn intel_gpu_time_counters_deduplicate_shared_fds_and_processes() {
        let fixture = "drm-engine-render: 100000000 ns\ndrm-engine-capacity-render: 1\n";
        let mut before = gpu_fixture("i915", fixture, "10:100");
        merge_gpu_counters(&mut before, gpu_fixture("i915", fixture, "10:100"));
        merge_gpu_counters(&mut before, gpu_fixture("i915", fixture, "11:200"));
        assert_eq!(before.len(), 1);
        let after = fixture.replace("100000000", "600000000");
        let mut current = gpu_fixture("i915", &after, "10:100");
        merge_gpu_counters(&mut current, gpu_fixture("i915", &after, "11:200"));
        let usage = gpu_usage(&mut current, &before, 1., 2).unwrap();
        assert_eq!(usage["percent"], 50.);
        assert_eq!(usage["process_count"], 2);
        // PID reuse or a changed shared-owner set requires a new baseline.
        let mut replaced = gpu_fixture("i915", &after, "10:300");
        assert!(gpu_usage(&mut replaced, &before, 1., 1).is_none());
    }

    #[test]
    fn intel_xe_cycles_use_gpu_clock_and_engine_capacity() {
        let old = "drm-cycles-compute: 100\ndrm-total-cycles-compute: 1000\ndrm-engine-capacity-compute: 2\n";
        let new = "drm-cycles-compute: 400\ndrm-total-cycles-compute: 1200\ndrm-engine-capacity-compute: 2\n";
        let before = gpu_fixture("xe", old, "10:100");
        let mut current = gpu_fixture("xe", new, "10:100");
        let usage = gpu_usage(&mut current, &before, 12., 1).unwrap();
        assert_eq!(usage["engine_percent"]["compute"], 150.);
        assert_eq!(usage["busiest_engine_percent"], 75.);
        let mut telemetry = json!({"gpu_process":usage});
        add_gpu_percent(&mut telemetry, &[]);
        assert_eq!(telemetry["gpu_pct"], 75.);
        assert_eq!(telemetry["gpu_pct_source"], "proc_fdinfo_lts_gpu");
        add_gpu_percent(&mut telemetry, &[42.]);
        assert_eq!(telemetry["gpu_pct"], 42.);
        assert_eq!(telemetry["gpu_pct_source"], "sysfs_gpu_busy_percent");
    }

    #[test]
    fn intel_gpu_counter_regression_retains_high_water_mark() {
        let before = gpu_fixture("i915", "drm-engine-render: 1000 ms", "10:100");
        let mut regressed = gpu_fixture("i915", "drm-engine-render: 800 ms", "10:100");
        assert_eq!(gpu_usage(&mut regressed, &before, 1., 1).unwrap()["percent"], 0.);
        assert_eq!(regressed.values().next().unwrap().busy, 1_000_000_000);
        let mut recovered = gpu_fixture("i915", "drm-engine-render: 1100 ms", "10:100");
        assert_eq!(gpu_usage(&mut recovered, &regressed, 1., 1).unwrap()["percent"], 10.);
        let before = gpu_fixture("xe", "drm-cycles-render: 100\ndrm-total-cycles-render: 1000", "10:100");
        let mut regressed = gpu_fixture("xe", "drm-cycles-render: 80\ndrm-total-cycles-render: 900", "10:100");
        assert!(gpu_usage(&mut regressed, &before, 1., 1).is_none());
        assert_eq!(regressed.values().next().unwrap().total, Some(1000));
    }

    #[test]
    fn intel_gpu_missing_or_invalid_samples_do_not_fabricate_utilization() {
        for fields in ["drm-cycles-render: 100", "drm-engine-render: 20 ns\ndrm-engine-capacity-render: 0", "drm-engine-render: 100 bananas", "drm-engine-render: 18446744073709551615 ms"] {
            assert!(gpu_fixture("xe", fields, "10:100").is_empty());
        }
        assert!(gpu_fixture("amdgpu", "drm-engine-render: 10 ns", "10:100").is_empty());
        let mut first = gpu_fixture("i915", "drm-engine-render: 10 ns", "10:100");
        assert!(gpu_usage(&mut first, &BTreeMap::new(), 1., 1).is_none());
        let mut telemetry = json!({});
        add_gpu_percent(&mut telemetry, &[f64::NAN, f64::INFINITY, -1., 101.]);
        assert!(telemetry.get("gpu_pct").is_none());
    }

    #[test]
    fn intel_gpu_time_and_cycle_forms_are_not_double_counted() {
        let both = "drm-engine-render: 100 ns\ndrm-cycles-render: 10\ndrm-total-cycles-render: 100\n";
        let counters = gpu_fixture("xe", both, "10:100");
        assert_eq!(counters.len(), 1);
        assert!(counters.values().next().unwrap().total.is_none());
    }

    #[test]
    fn restart_preserves_public_leases_prunes_expired_and_reloads_hits() {
        let mut hub = test_hub("restart-safe");
        let items = vec![json!({"id":"mo-999001"}), json!({"id":"mo-999002"})];
        hub.persist_records("public_problem_queue.jsonl", &items).unwrap();
        hub.pool = items;
        let (_, reg) = hub.handle("POST", "/public/register", json!({"handle":"alice"}), "", "");
        let nid = s(&reg, "node_id");
        let tok = s(&reg, "node_token");
        let (code, leased) = hub.handle("POST", "/public/lease", json!({"node_id":&nid,"node_token":&tok,"ttl_sec":600}), "", "");
        assert_eq!(code, 200);
        assert_eq!(leased["problem"]["id"], "mo-999001");
        assert_eq!(hub.handle("POST", "/hit", json!({"task":"oeis-a085053","n":42}), "", "").0, 200);
        // Inject an already-expired lease to verify pruning on restart.
        hub.leases.insert("mo-expired".into(), json!({"node_id":"x","expires_at":1}));
        hub.save_leases().unwrap();

        let mut loaded = restart(&hub);
        assert!(loaded.leases.contains_key("mo-999001"));
        assert!(!loaded.leases.contains_key("mo-expired"));
        assert_eq!(loaded.hits.len(), 1);
        assert_eq!(loaded.hits[0]["n"], 42);
        // Next lease after restart must not duplicate mo-999001.
        let (code2, leased2) = loaded.handle("POST", "/public/lease", json!({"node_id":&nid,"node_token":&tok,"ttl_sec":600}), "", "");
        assert_eq!(code2, 200);
        assert_eq!(leased2["problem"]["id"], "mo-999002");
    }

    #[test]
    fn work_lease_rolls_back_in_memory_cursor_on_persist_failure() {
        let mut hub = test_hub("work-lease-rollback");
        let orig_cursor = hub.cursors["oeis-a085053"].clone();
        let orig_issued = hub.issued;
        let blocked = hub.dir.join(format!("iroh_work_leases.tmp.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let (code, _) = hub.handle("POST", "/work/lease", json!({"task":"oeis-a085053","span":1000}), "", "");
        assert_eq!(code, 503);
        assert_eq!(hub.cursors["oeis-a085053"], orig_cursor);
        assert_eq!(hub.issued, orig_issued);
        fs::remove_dir(&blocked).unwrap();
    }

}
