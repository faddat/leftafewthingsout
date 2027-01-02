use crate::security::valid_id;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(crate) fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()))
}

#[cfg(not(unix))]
pub(crate) fn hostname() -> String {
    env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(unix)]
pub(crate) fn hostname() -> String {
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
    at: Option<Instant>,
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
pub(crate) struct GpuCounter {
    pub(crate) engine: String,
    pub(crate) group: String,
    pub(crate) busy: u64,
    pub(crate) total: Option<u64>,
    pub(crate) capacity: u64,
    pub(crate) owners: BTreeSet<String>,
}

// Kernel ABI: https://docs.kernel.org/gpu/drm-usage-stats.html
pub(crate) fn parse_intel_fdinfo(text: &str, owner: &str) -> BTreeMap<String, GpuCounter> {
    let values: BTreeMap<_, _> = text
        .lines()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let mut out = BTreeMap::new();
    let Some(driver) = values
        .get("drm-driver")
        .filter(|v| ["i915", "xe"].contains(v))
    else {
        return out;
    };
    let (Some(client), Some(device)) = (values.get("drm-client-id"), values.get("drm-pdev")) else {
        return out;
    };
    if client.is_empty() || device.is_empty() {
        return out;
    }
    for (name, value) in &values {
        let (engine, busy, total, unit) = if let Some(engine) = name.strip_prefix("drm-engine-") {
            let mut parts = value.split_whitespace();
            let Some(n) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            let scale = match parts.next() {
                Some("ns") => 1,
                Some("us") => 1_000,
                Some("ms") => 1_000_000,
                _ => continue,
            };
            if parts.next().is_some() {
                continue;
            }
            let Some(ns) = n.checked_mul(scale) else {
                continue;
            };
            (engine, ns, None, "ns")
        } else if let Some(engine) = name.strip_prefix("drm-cycles-") {
            // Prefer engine-time when a driver exports both forms for an engine.
            if values.contains_key(format!("drm-engine-{engine}").as_str()) {
                continue;
            }
            let Some(busy) = value.parse::<u64>().ok() else {
                continue;
            };
            let Some(total) = values
                .get(format!("drm-total-cycles-{engine}").as_str())
                .and_then(|v| v.parse::<u64>().ok())
            else {
                continue;
            };
            (engine, busy, Some(total), "cycles")
        } else {
            continue;
        };
        if engine.is_empty() {
            continue;
        }
        let capacity = match values.get(format!("drm-engine-capacity-{engine}").as_str()) {
            Some(v) => match v.parse::<u64>() {
                Ok(n) if n > 0 => n,
                _ => continue,
            },
            None => 1,
        };
        let group = format!("{driver}:{device}:{engine}");
        out.insert(
            format!("{driver}:{device}:{client}:{engine}:{unit}"),
            GpuCounter {
                engine: engine.into(),
                group,
                busy,
                total,
                capacity,
                owners: BTreeSet::from([owner.to_owned()]),
            },
        );
    }
    out
}

pub(crate) fn merge_gpu_counters(
    target: &mut BTreeMap<String, GpuCounter>,
    incoming: BTreeMap<String, GpuCounter>,
) {
    for (key, value) in incoming {
        target
            .entry(key)
            .and_modify(|old| {
                old.busy = old.busy.max(value.busy);
                old.total = old.total.max(value.total);
                old.owners.extend(value.owners.iter().cloned());
            })
            .or_insert(value);
    }
}

fn intel_gpu_counters() -> (BTreeMap<String, GpuCounter>, usize) {
    let mut counters = BTreeMap::new();
    let mut processes = HashSet::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return (counters, 0);
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .chars()
            .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let dir = entry.path();
        if fs::read_to_string(dir.join("comm"))
            .unwrap_or_default()
            .trim()
            != "lts-gpu"
        {
            continue;
        }
        let Ok(stat) = fs::read_to_string(dir.join("stat")) else {
            continue;
        };
        let Some(start) = stat
            .rsplit_once(") ")
            .and_then(|(_, tail)| tail.split_whitespace().nth(19))
        else {
            continue;
        };
        let owner = format!("{}:{start}", entry.file_name().to_string_lossy());
        let Ok(fds) = fs::read_dir(dir.join("fdinfo")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(text) = fs::read_to_string(fd.path()) else {
                continue;
            };
            let parsed = parse_intel_fdinfo(&text, &owner);
            if !parsed.is_empty() {
                processes.insert(owner.clone());
            }
            // A shared DRM file can appear in several processes as well as dup'd FDs.
            merge_gpu_counters(&mut counters, parsed);
        }
    }
    (counters, processes.len())
}

pub(crate) fn gpu_usage(
    current: &mut BTreeMap<String, GpuCounter>,
    previous: &BTreeMap<String, GpuCounter>,
    seconds: f64,
    process_count: usize,
) -> Option<Value> {
    if !seconds.is_finite() || seconds <= 0. {
        return None;
    }
    let mut engines: BTreeMap<String, f64> = BTreeMap::new();
    let mut groups: BTreeMap<String, f64> = BTreeMap::new();
    for (key, counter) in current {
        let Some(old) = previous.get(key) else {
            continue;
        };
        if old.owners != counter.owners || old.capacity != counter.capacity {
            continue;
        }
        // DRM permits temporary regressions: keep the high-water mark until catch-up.
        counter.busy = counter.busy.max(old.busy);
        let delta = counter.busy - old.busy;
        let denominator = match (counter.total, old.total) {
            (None, None) => seconds * 1e9,
            (Some(total), Some(before)) => {
                counter.total = Some(total.max(before));
                if total <= before {
                    continue;
                }
                (total - before) as f64
            }
            _ => continue,
        };
        let pct = delta as f64 / denominator * 100.;
        *engines.entry(counter.engine.clone()).or_default() += pct;
        *groups.entry(counter.group.clone()).or_default() += pct / counter.capacity as f64;
    }
    if engines.is_empty() {
        return None;
    }
    let total = engines.values().sum::<f64>();
    let busiest = groups.values().copied().fold(0., f64::max).clamp(0., 100.);
    for pct in engines.values_mut() {
        *pct = (*pct * 10.).round() / 10.;
    }
    Some(json!({
        "percent": (total * 10.).round() / 10.,
        "busiest_engine_percent": (busiest * 10.).round() / 10.,
        "engine_percent": engines,
        "sample_seconds": seconds,
        "process_count": process_count,
        "source": "proc_fdinfo",
        "label": "lts-gpu Intel aggregate engine utilization (%)"
    }))
}

pub(crate) fn add_gpu_percent(v: &mut Value, busy: &[f64]) {
    let valid: Vec<_> = busy
        .iter()
        .copied()
        .filter(|n| n.is_finite() && (0. ..=100.).contains(n))
        .collect();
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
    static CACHE: OnceLock<Mutex<UtilizationSample>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(UtilizationSample::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let at = Instant::now();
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
    let mut out = json!({
        "cpu_pct": null,
        "cpu_sample_seconds": elapsed,
        "cpu_source": "proc_stat_delta",
        "cpu_cores": ticks.map(|(_, _, cores)| cores)
    });
    if let (Some((total, idle)), Some((old_total, old_idle))) = (cpu, cache.cpu) {
        if let (Some(dt), Some(di)) = (total.checked_sub(old_total), idle.checked_sub(old_idle)) {
            if dt > 0 && di <= dt {
                out["cpu_pct"] = json!(((dt - di) as f64 / dt as f64 * 1000.).round() / 10.);
            }
        }
    }
    if let Some(usage) =
        elapsed.and_then(|seconds| gpu_usage(&mut gpu, &cache.gpu, seconds, process_count))
    {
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
    json!({"stale": age.is_none_or(|a| a > 300), "age_seconds": age})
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
            v["rust_workers"][key] = json!({
                "epoch": state["epoch"].as_u64(),
                "f": state["f"].as_u64(),
                "max_f": state["max_f"].as_u64(),
                "window": state["window"].as_u64()
            });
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
pub(crate) fn load_averages() -> Vec<f64> {
    let mut loads = [0f64; 3];
    let count = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
    loads[..count.clamp(0, 3) as usize].to_vec()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn load_averages() -> Vec<f64> {
    // Preserve the unavailable-sensor representation on platforms without getloadavg.
    Vec::new()
}

pub(crate) fn telemetry() -> Value {
    let mut v = json!({"host": hostname(), "ts": now(), "loadavg": load_averages(), "engines": {}});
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
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|p| fs::read_to_string(p).ok()?.trim().parse().ok())
        .collect();
    let util = utilization();
    if let (Some(dst), Some(src)) = (v.as_object_mut(), util.as_object()) {
        dst.extend(src.clone());
    }
    add_gpu_percent(&mut v, &busy);
    let temp = glob::glob("/sys/class/thermal/thermal_zone*")
        .into_iter()
        .flatten()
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
