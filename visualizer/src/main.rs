#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod ui;
use regex::Regex;
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

// Allow two 30-second dashboard refresh intervals plus collection latency.
const MAX_SAMPLE_SECONDS: f64 = 75.;
const SSE_TICK_INTERVAL: Duration = Duration::from_secs(5);

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn add_header<R: Read>(response: &mut tiny_http::Response<R>, name: &str, value: &str) {
    if let Ok(header) = tiny_http::Header::from_bytes(name, value) {
        response.add_header(header);
    }
}

fn format_sse_tick(payload: &Value) -> Option<String> {
    let encoded = serde_json::to_string(payload).ok()?;
    Some(format!("data: {encoded}\n\n"))
}

fn write_sse_chunk(writer: &mut dyn Write, frame: &str) -> std::io::Result<()> {
    write!(writer, "{:x}\r\n{frame}\r\n", frame.len())?;
    writer.flush()
}

fn serve_sse_stream(request: tiny_http::Request, state: Arc<Mutex<State>>, interval: Duration) {
    let mut writer = request.into_writer();
    let headers = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/event-stream; charset=utf-8\r\n",
        "Cache-Control: no-cache, no-store\r\n",
        "Access-Control-Allow-Origin: *\r\n",
        "Transfer-Encoding: chunked\r\n",
        "X-Accel-Buffering: no\r\n",
        "\r\n"
    );
    if writer.write_all(headers.as_bytes()).is_err() || writer.flush().is_err() {
        return;
    }
    loop {
        let payload = {
            let data = lock_unpoisoned(&state).telemetry();
            ui::status_json(&data)
        };
        let Some(frame) = format_sse_tick(&payload) else {
            break;
        };
        if write_sse_chunk(&mut *writer, &frame).is_err() {
            break;
        }
        thread::sleep(interval);
    }
}

fn hub_port(configured: Option<&str>) -> u16 {
    configured
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .unwrap_or(7420)
}

fn hub_url(path: &str) -> String {
    let configured = std::env::var("LTS_HUB_PORT").ok();
    format!("http://127.0.0.1:{}{path}", hub_port(configured.as_deref()))
}

fn gpu_percent(sample: &Value) -> Option<f64> {
    let value = sample["gpu_pct"]
        .as_f64()
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))?;
    // Kernel snapshot readings need no interval. Delta-derived readings do.
    let interval_required = sample["gpu_source"] == "proc_fdinfo_drm_engine_delta";
    if interval_required || !sample["gpu_sample_seconds"].is_null() {
        sample["gpu_sample_seconds"]
            .as_f64()
            .filter(|s| s.is_finite() && *s > 0. && *s <= MAX_SAMPLE_SECONDS)?;
    }
    Some(value)
}

fn hub_gpu(sample: &Value, peers: &serde_json::Map<String, Value>, fresh: bool) -> Value {
    let own_peer = sample["host"].as_str().and_then(|host| peers.get(host));
    let selected = if fresh && gpu_percent(sample).is_some() {
        Some((
            sample,
            "hub telemetry",
            "whole device",
            "sysfs gpu_busy_percent",
        ))
    } else {
        own_peer
            .filter(|p| p["online"] == true && gpu_percent(p).is_some())
            .map(|peer| {
                (
                    peer,
                    "same-host worker heartbeat",
                    "worker-reported GPU utilization; scope unspecified",
                    "worker heartbeat",
                )
            })
    };
    let Some((reading, origin, scope, source)) = selected else {
        return json!({"gpu_pct":null,"gpu_source":null,"gpu_scope":null,"gpu_sample_seconds":null,"gpu_telemetry_source":null});
    };
    json!({"gpu_pct":gpu_percent(reading),"gpu_source":reading["gpu_source"].as_str().unwrap_or(source),
        "gpu_scope":reading["gpu_scope"].as_str().unwrap_or(scope),"gpu_sample_seconds":reading["gpu_sample_seconds"],
        "gpu_clients":reading["gpu_clients"],"gpu_engine_pct":reading["gpu_engine_pct"],"gpu_telemetry_source":origin})
}

// Worker heartbeats arrive every 15 seconds. Preserve their fields (including
// Jacob's worker mode and host metrics), but never expose old readings as live.
fn normalized_peers(hub: &Value, at: f64) -> serde_json::Map<String, Value> {
    let mut peers = serde_json::Map::new();
    for (name, raw) in hub["peers"].as_object().into_iter().flatten() {
        let Some(mut fields) = raw.as_object().cloned() else {
            continue;
        };
        let age = raw["last_seen"]
            .as_f64()
            .filter(|t| t.is_finite())
            .map(|t| at - t);
        let fresh =
            hub["ok"] == true && age.is_some_and(|v| (0.0..=MAX_SAMPLE_SECONDS).contains(&v));
        fields.insert("online".into(), json!(fresh));
        fields.insert("stale".into(), json!(!fresh));
        fields.insert("telemetry_stale".into(), json!(!fresh));
        fields.insert("age_seconds".into(), json!(age));
        fields.insert("sample_age_seconds".into(), json!(age));
        fields.insert(
            "telemetry_source".into(),
            json!("worker heartbeat; host metrics are self-reported"),
        );
        fields.insert(
            "gpu_pct".into(),
            json!(if fresh { gpu_percent(raw) } else { None }),
        );
        if !fresh || fields["gpu_pct"].is_null() {
            fields.insert("gpu_sample_seconds".into(), Value::Null);
            fields.insert("gpu_engine_pct".into(), Value::Null);
            fields.insert("gpu_clients".into(), Value::Null);
        }
        let lease_age = raw["lease_age_seconds"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.)
            .zip(age.filter(|v| *v >= 0.))
            .map(|(a, d)| a + d);
        let lease = &raw["lease"];
        let lease_valid = lease["start"]
            .as_u64()
            .zip(lease["end"].as_u64())
            .zip(lease["next"].as_u64())
            .is_some_and(|((start, end), next)| end > start && next >= start && next <= end);
        let lease_fresh = fresh
            && lease_valid
            && raw["lease_stale"] == false
            && lease_age.is_some_and(|a| a <= MAX_SAMPLE_SECONDS);
        fields.insert("lease_age_seconds".into(), json!(lease_age));
        fields.insert("lease_stale".into(), json!(!lease_fresh));
        if !lease_fresh
            || !raw["lease_rate_per_second"]
                .as_f64()
                .is_some_and(|v| v.is_finite() && v >= 0.)
        {
            fields.insert("lease_rate_per_second".into(), Value::Null);
        }
        if !fresh {
            for key in [
                "cpu_busy_pct",
                "cpu_pct",
                "gpu_pct",
                "gpu_process",
                "load_1m",
                "loadavg",
                "load_per_core_pct",
                "ram_used_gib",
                "ram_used_pct",
                "package_celsius",
                "nvme_cur",
                "mitm_f",
            ] {
                fields.insert(key.into(), Value::Null);
            }
            for key in [
                "active",
                "cpu_worker_active",
                "gpu_active",
                "ram_worker_active",
                "mixed_worker_active",
            ] {
                fields.insert(key.into(), json!(false));
            }
            fields.insert("reported_status".into(), raw["status"].clone());
            fields.insert("status".into(), json!("stale"));
            fields.insert("cpu_sample_seconds".into(), Value::Null);
            fields.insert("package_throttle_count".into(), Value::Null);
        } else {
            for key in ["cpu_busy_pct", "cpu_pct", "gpu_pct", "ram_used_pct"] {
                if !fields
                    .get(key)
                    .and_then(Value::as_f64)
                    .is_some_and(|v| v.is_finite() && (0.0..=100.0).contains(&v))
                {
                    fields.insert(key.into(), Value::Null);
                }
            }
            if !raw["cpu_sample_seconds"]
                .as_f64()
                .is_some_and(|v| v > 0. && v <= MAX_SAMPLE_SECONDS)
            {
                fields.insert("cpu_busy_pct".into(), Value::Null);
            }
            let cores = raw["cpu_cores"].as_u64().filter(|v| *v > 0);
            let load = raw["load_1m"]
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0);
            fields.insert(
                "load_per_core_pct".into(),
                json!(load.zip(cores).map(|(l, c)| round(l / c as f64 * 100., 1))),
            );
            let used = raw["ram_used_gib"]
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.);
            let total = raw["ram_gib"].as_f64().filter(|v| v.is_finite() && *v > 0.);
            if fields.get("ram_used_pct").is_none_or(Value::is_null) {
                fields.insert(
                    "ram_used_pct".into(),
                    json!(used
                        .zip(total)
                        .filter(|(u, t)| u <= t)
                        .map(|(u, t)| round(u / t * 100., 1))),
                );
            }
        }
        peers.insert(name.clone(), Value::Object(fields));
    }
    peers
}

const LOCAL_MAC: &str = "macbook-m2-max";

// The signer reports both through the visualizer and the hostname-based client.
// Never infer identity from similar hardware or from CPU usage.
fn inventory(
    peers: &mut serde_json::Map<String, Value>,
    mac: &Value,
    hub: &Value,
    hostname: &str,
    expected: Option<usize>,
) -> Value {
    let raw_count = peers.len();
    let short = hostname.trim().trim_end_matches(".local");
    let hub_name = hub["host"].as_str().filter(|s| !s.is_empty());
    let mut aliases = Vec::new();
    peers.retain(|name, peer| {
        if Some(name.as_str()) == hub_name {
            return false;
        }
        let local = !short.is_empty()
            && name.trim_end_matches(".local").eq_ignore_ascii_case(short)
            && matches!(peer["os"].as_str(), Some("darwin" | "macos"));
        if local && name != LOCAL_MAC {
            aliases.push(name.clone());
            return false;
        }
        true
    });
    let mut machines = serde_json::Map::new();
    machines.insert(
        LOCAL_MAC.into(),
        json!({"role":"signer","online":true,
        "aliases":aliases,"cpu_pct":mac["cpu_busy_pct"],"gpu_pct":mac["gpu_pct"],"gpu_source":mac["gpu_source"],"gpu_scope":mac["gpu_scope"],
        "ram_used_pct":mac["ram_used_pct"],"cpu_cores":mac["cpu_cores"]}),
    );
    if let Some(name) = hub_name {
        machines.insert(
            name.into(),
            json!({"role":"hub","online":hub["telemetry_stale"]==false,
            "cpu_pct":hub["cpu_busy_pct"],"gpu_pct":hub["gpu_pct"],"gpu_source":hub["gpu_source"],"gpu_scope":hub["gpu_scope"],
            "ram_used_pct":hub["ram_used_pct"],"cpu_cores":hub["cpu_cores"]}),
        );
    }
    for (name, p) in peers.iter().filter(|(name, _)| name.as_str() != LOCAL_MAC) {
        machines.insert(
            name.clone(),
            json!({"role":"worker","online":p["online"]==true,
            "cpu_pct":p["cpu_busy_pct"].as_f64().or_else(||p["cpu_pct"].as_f64()),
            "gpu_pct":p["gpu_pct"],"gpu_source":p["gpu_source"],"gpu_scope":p["gpu_scope"],"ram_used_pct":p["ram_used_pct"],"cpu_cores":p["cpu_cores"]}),
        );
    }
    let online = machines.values().filter(|m| m["online"] == true).count();
    json!({"machines":machines,"online":online,"reported_peer_ids":raw_count,
        "expected":expected,"missing":expected.map(|n|n.saturating_sub(online))})
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn round(x: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (x * m).round() / m
}
fn re(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn number(pattern: &str, text: &str) -> u64 {
    re(pattern)
        .and_then(|rx| rx.captures(text))
        .and_then(|c| c[1].parse().ok())
        .unwrap_or(0)
}
fn tail(path: &Path, count: u64) -> String {
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(count)));
    let mut bytes = Vec::new();
    let _ = f.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}
fn line(path: &Path) -> String {
    tail(path, 4096).lines().last().unwrap_or("").to_string()
}
fn modified(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.)
}
fn command(cmd: &str, args: &[&str]) -> String {
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let Some(output) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return String::new();
    };
    let reader = thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::BufReader::new(output).read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let mut success = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                success = status.success();
                break;
            }
            Ok(None) if start.elapsed() < Duration::from_secs(2) => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let output = reader.join().unwrap_or_default();
    if success {
        output
    } else {
        String::new()
    }
}
struct State {
    harness: PathBuf,
    client: Client,
    feeds: Arc<Mutex<Value>>,
    cached: Option<(f64, Value)>,
    history: Vec<Value>,
    heartbeat: f64,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ticks: Option<([u32; 4], Instant)>,
}
impl State {
    fn mac(&mut self) -> Value {
        let runs = self.harness.join("runs");
        let mut load = [0f64; 3];
        let load_count = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) };
        let loads: Vec<f64> = load[..load_count.max(0) as usize]
            .iter()
            .map(|n| round(*n, 2))
            .collect();
        let cores = thread::available_parallelism().ok().map(|n| n.get());
        let load_pct = loads
            .first()
            .copied()
            .zip(cores)
            .map(|(l, c)| round(l / c as f64 * 100., 1));
        let mut disk = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        let (free, total) = if unsafe { libc::statvfs(c"/".as_ptr(), disk.as_mut_ptr()) } == 0 {
            let d = unsafe { disk.assume_init() };
            (
                Some(round(d.f_bfree as f64 * d.f_frsize as f64 / 1073741824., 1)),
                Some(round(
                    d.f_blocks as f64 * d.f_frsize as f64 / 1073741824.,
                    1,
                )),
            )
        } else {
            (None, None)
        };
        #[allow(unused_mut)]
        let mut cpu_sample_seconds = Value::Null;
        #[allow(unused_mut)]
        let (mut cpu, mut gpu, mut ram, mut ram_total) =
            (Value::Null, Value::Null, Value::Null, Value::Null);
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn mach_host_self() -> u32;
                fn host_statistics(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
            }
            let sampled_at = Instant::now();
            let mut ticks = [0u32; 4];
            let mut count = 4;
            if unsafe {
                host_statistics(mach_host_self(), 3, ticks.as_mut_ptr().cast(), &mut count)
            } == 0
            {
                if let Some((prev, previous_at)) = self.ticks {
                    let elapsed = sampled_at.duration_since(previous_at).as_secs_f64();
                    cpu_sample_seconds = json!(round(elapsed, 3));
                    let diff: Vec<u64> = ticks
                        .iter()
                        .zip(prev)
                        .map(|(a, b)| a.wrapping_sub(b) as u64)
                        .collect();
                    let sum: u64 = diff.iter().sum();
                    if sum > 0 && elapsed > 0. && elapsed <= MAX_SAMPLE_SECONDS {
                        cpu = json!(round(100. * (1. - diff[2] as f64 / sum as f64), 1));
                    }
                }
                self.ticks = Some((ticks, sampled_at));
            } else {
                self.ticks = None;
            }
            let raw = command("ioreg", &["-r", "-c", "AGXAccelerator", "-d", "1"]);
            if let Some(c) =
                re(r#""Device Utilization %"\s*=\s*(\d+)"#).and_then(|rx| rx.captures(&raw))
            {
                gpu = c[1]
                    .parse::<u64>()
                    .ok()
                    .filter(|v| *v <= 100)
                    .map(|v| json!(v))
                    .unwrap_or(Value::Null);
            }
            let raw = command("vm_stat", &[]);
            let size = number(r"page size of (\d+)", &raw);
            let pages: HashMap<String, u64> = re(r"(?m)^([^:\n]+):\s+(\d+)")
                .map(|rx| {
                    rx.captures_iter(&raw)
                        .map(|c| (c[1].to_string(), c[2].parse().unwrap_or(0)))
                        .collect()
                })
                .unwrap_or_default();
            let mut physical = 0u64;
            let mut len = 8usize;
            if unsafe {
                libc::sysctlbyname(
                    c"hw.memsize".as_ptr(),
                    (&mut physical as *mut u64).cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            } == 0
                && physical > 0
            {
                ram_total = json!(round(physical as f64 / 1073741824., 1));
                let keys = [
                    "Anonymous pages",
                    "Pages wired down",
                    "Pages occupied by compressor",
                ];
                if size > 0 && keys.iter().all(|k| pages.contains_key(*k)) {
                    let used: u64 = keys.iter().map(|k| pages[*k]).sum();
                    ram = json!(round(100. * used as f64 * size as f64 / physical as f64, 1));
                }
            }
        }
        let worker = self.worker_stats();
        let mut engines = json!({});
        let mut statuses = json!({});
        for (key, name) in [
            ("metal", "mac_metal_hits.log"),
            ("ram_mitm", "mac_ram_hits.log"),
            ("nvme_prime", "mac_nvme_hits.log"),
            ("pari_gp", "mac_pari_z3.log"),
        ] {
            let path = runs.join(name);
            let updated = modified(&path);
            let current = updated > 0. && (0.0..120.0).contains(&(now() - updated));
            engines[key] = if current {
                json!(line(&path))
            } else {
                Value::Null
            };
            statuses[key] =
                json!({"stale":!current,"updated":if updated>0.{Some(updated as u64)}else{None}});
        }
        let nvme = engines["nvme_prime"].as_str().unwrap_or("");
        let (cur, max) = re(r"verified<=(\d+)\s*/\s*(\d+)")
            .and_then(|rx| rx.captures(nvme))
            .map(|c| (c[1].parse::<u64>().ok(), c[2].parse::<u64>().ok()))
            .unwrap_or((None, None));
        #[allow(unused_mut)]
        let mut thermal = Value::Null;
        #[cfg(target_os = "macos")]
        {
            let raw = command("pmset", &["-g", "therm"]);
            if let Some(c) = re(r"CPU_Speed_Limit\s*=\s*(\d+)").and_then(|rx| rx.captures(&raw)) {
                thermal = json!(format!("CPU speed limit {}%", &c[1]));
            } else if raw.contains("No thermal warning level has been recorded") {
                thermal = json!("No recorded thermal warning");
            }
        }
        let gpu_active = worker["gpu"]["active"] == true;
        let cpu_active = worker["cpu"]["active"] == true;
        let mitm_f = if cpu_active {
            worker["cpu"]["progress"]["f"].clone()
        } else {
            Value::Null
        };
        json!({"host":"macbook-m2-max","cpu_cores":cores,"loadavg":loads,"load_per_core_pct":load_pct,"ram_total_gib":ram_total,"cpu_busy_pct":cpu,"cpu_sample_seconds":cpu_sample_seconds,"cpu_source":"mach_host_statistics_delta","cpu_scope":"whole host, all jobs","gpu_scope":"whole device, all jobs","gpu_source":"ioreg AGXAccelerator Device Utilization %","gpu_activity_source":"Rust worker checkpoint freshness, not GPU utilization","sampled_at":now(),"ram_used_pct":ram,"thermal_pressure":thermal,"gpu_name":"Apple M2 Max Metal GPU","gpu_pct":gpu,"gpu_active":gpu_active,"cpu_worker_active":cpu_active,"disk_free_gib":free,"disk_total_gib":total,"metal_a000215":null,"metal_a085053":null,"nvme_cur":cur,"nvme_max":max,"mitm_f":mitm_f,"engines":engines,"engine_status":statuses})
    }

    fn hub(&mut self, mac: &Value) -> Value {
        if now() - self.heartbeat >= 12. {
            self.heartbeat = now();
            let body = json!({"peer":"macbook-m2-max","os":"macos","cpu_cores":mac["cpu_cores"],"ram_gib":mac["ram_total_gib"],"cpu_sample_seconds":mac["cpu_sample_seconds"],"cpu_busy_pct":mac["cpu_busy_pct"],"gpu":"Apple M2 Max Metal","load_1m":mac["loadavg"][0],"load_per_core_pct":mac["load_per_core_pct"],"ram_used_pct":mac["ram_used_pct"],"gpu_pct":mac["gpu_pct"],"nvme_cur":mac["nvme_cur"],"mitm_f":mac["mitm_f"],"status":if mac["cpu_worker_active"]==true||mac["gpu_active"]==true{"computing"}else{"connected"}});
            let _ = self
                .client
                .post(hub_url("/heartbeat"))
                .timeout(Duration::from_millis(1500))
                .json(&body)
                .send();
        }
        let start = Instant::now();
        match self
            .client
            .get(hub_url("/health"))
            .timeout(Duration::from_secs(2))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json::<Value>())
        {
            Ok(mut v) if v.is_object() => {
                v["rtt_ms"] = json!(round(start.elapsed().as_secs_f64() * 1000., 1));
                v
            }
            other => {
                json!({"ok":false,"error":format!("Invalid or unavailable hub: {other:?}"),"rtt_ms":-1,"hub":{},"peers":{}})
            }
        }
    }
    fn worker_stats(&self) -> Value {
        let dir = self.harness.join("runs/mac-worker");
        let mut result =
            json!({"available":dir.is_dir(),"lease":null,"sextic":null,"recent_events":[]});
        for (key, file) in [("lease", "lease.json"), ("sextic", "sextic.json")] {
            let path = dir.join(file);
            if let Ok(bytes) = fs::read(&path) {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    result[key] = value;
                    result[format!("{key}_updated").as_str()] = json!(modified(&path) as u64);
                }
            }
        }
        let chunk = tail(&dir.join("events.jsonl"), 24576);
        let mut events: Vec<Value> = chunk
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        if events.len() > 24 {
            events.drain(..events.len() - 24);
        }
        result["recent_events"] = json!(events);
        for (key, state_dir) in [
            ("cpu", dir.clone()),
            ("gpu", self.harness.join("runs/metal-worker")),
        ] {
            let checkpoint = if key == "cpu"
                && modified(&state_dir.join("sextic.json"))
                    >= modified(&state_dir.join("lease.json"))
            {
                state_dir.join("sextic.json")
            } else {
                state_dir.join("lease.json")
            };
            let updated = modified(&checkpoint);
            let progress: Value = fs::read(&checkpoint)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or(Value::Null);
            let recent =
                progress.is_object() && updated > 0. && (0.0..120.0).contains(&(now() - updated));
            result[key] = json!({"progress":progress,"updated":if updated>0.{Some(updated as u64)}else{None},"active":recent,"stale":!recent,"activity_source":"checkpoint modification time; does not establish current process liveness"});
        }

        result
    }
    fn workers(&self) -> Vec<Value> {
        let manifest: Value = fs::read(self.harness.join("runs/agy_v2_live_c2/arms_manifest.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let brain = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(".gemini/antigravity-cli/brain");
        let mut out = vec![];
        for w in manifest["workers"].as_array().into_iter().flatten() {
            let arm = w["arm"].as_str().unwrap_or("");
            let role = w["role"].as_str().unwrap_or(arm);
            let id = w["conversation_id"].as_str().unwrap_or("");
            let tr = brain
                .join(id)
                .join(".system_generated/logs/transcript.jsonl");
            let ts = modified(&tr);
            let chunk = tail(&tr, 24576);
            let problem = re(r"(?:mo|mse|oeis|arxiv)-[a-z0-9.\-]+")
                .and_then(|rx| rx.find_iter(&chunk).last().map(|m| m.as_str().to_string()))
                .unwrap_or_else(|| "screening".into());
            out.push(json!({"id":role.split_whitespace().next().unwrap_or(id.get(..8).unwrap_or(id)),"arm":arm,"model":w["model"].as_str().unwrap_or(""),"problem":problem,"status":if ts==0.{"active"}else if now()-ts<240.{"working"}else{"idle"},"last_ts":ts as u64}));
        }
        out
    }
    fn audit(&self) -> (Vec<Value>, Value) {
        let text = fs::read_to_string(self.harness.join("LAB_NOTES.md")).unwrap_or_default();
        let notes = text
            .rsplit("### Local Receipt Audit Refresh")
            .next()
            .unwrap_or("")
            .split("###")
            .next()
            .unwrap_or("");
        let mut arms = vec![];
        let mut summary = json!({});
        for line in notes.lines().filter(|l| l.starts_with('|')) {
            let cells: Vec<String> = line
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().replace('*', ""))
                .collect();
            if cells.len() != 5 {
                continue;
            }
            let (Ok(roots), Ok(pts), Ok(rate)) = (
                cells[1].parse::<u64>(),
                cells[2].replace(',', "").parse::<u64>(),
                cells[4].parse::<f64>(),
            ) else {
                continue;
            };
            if cells[0].starts_with("Combined") {
                summary = json!({"roots":roots,"liquid_pts":pts,"rate":rate});
            } else if cells[0].starts_with("V2-") {
                arms.push(json!({"roots":roots,"pts":pts,"pts_per_1m_nc":rate,"arm":cells[0].chars().skip(5).collect::<String>(),"color":(["#38bdf8","#34d399","#fbbf24"][arms.len()%3])}));
            }
        }
        (arms, summary)
    }
    fn telemetry(&mut self) -> Value {
        let ts = now();
        if let Some((at, data)) = &self.cached {
            if ts - at < 1.2 {
                return data.clone();
            }
        }
        let mac = self.mac();
        let hub = self.hub(&mac);
        let mut peers = normalized_peers(&hub, now());
        let leaderboard = if hub["ok"] == true {
            self.client
                .get(hub_url("/public/leaderboard"))
                .timeout(Duration::from_millis(1500))
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json::<Value>())
                .ok()
                .and_then(|v| v["leaderboard"].as_array().cloned())
                .unwrap_or_default()
        } else {
            vec![]
        };
        let nodes = hub["public_nodes"].as_array().cloned().unwrap_or_default();
        let mut public = json!({"public_nodes":nodes,"public_nodes_online":hub["public_nodes_online"].as_u64().filter(|n|*n>0).unwrap_or(nodes.len() as u64),"protocol_economics":hub["protocol_economics"].as_object().cloned().unwrap_or_default(),"ledger_head_sha256":hub["ledger_head_sha256"].as_str().unwrap_or(""),"leaderboard":leaderboard});
        for key in [
            "public_nodes_registered",
            "public_queue_depth",
            "public_pending_verifications",
            "ledger_length",
        ] {
            public[key] = json!(hub[key].as_u64().unwrap_or(0));
        }
        let mut sample = hub["hub"].clone();
        let sample_age = sample["ts"].as_f64().map(|at| now() - at);
        let hub_fresh = hub["ok"] == true
            && sample_age.is_some_and(|age| (-5.0..=MAX_SAMPLE_SECONDS).contains(&age));
        if sample.is_object() {
            if !hub_fresh {
                for key in [
                    "cpu_pct",
                    "gpu_pct",
                    "gpu_process",
                    "package_celsius",
                    "mem_gib",
                    "loadavg",
                ] {
                    sample[key] = Value::Null;
                }
                if let Some(statuses) = sample["rust_worker_status"].as_object_mut() {
                    for status in statuses.values_mut() {
                        if status.is_object() {
                            status["stale"] = json!(true);
                        }
                    }
                }
                sample["engines"] = json!({});
            }
            if !sample["cpu_sample_seconds"]
                .as_f64()
                .is_some_and(|s| s > 0. && s <= MAX_SAMPLE_SECONDS)
            {
                sample["cpu_pct"] = Value::Null;
            }
            if !sample["gpu_process"].is_null()
                && !sample["gpu_process"]["sample_seconds"]
                    .as_f64()
                    .is_some_and(|s| s > 0. && s <= MAX_SAMPLE_SECONDS)
            {
                sample["gpu_process"] = Value::Null;
            }
        }
        // Checkpoint ages are reported relative to the hub snapshot, not this request.
        // Missing, malformed or future-dated observations must never imply activity.
        if sample.is_object() {
            if !sample["rust_worker_status"].is_object() {
                sample["rust_worker_status"] = json!({});
            }
            for key in ["cpu", "gpu", "ram", "mixed"] {
                let row = &sample["rust_workers"][key];
                let valid_checkpoint = if key == "cpu" || key == "gpu" {
                    row["start"]
                        .as_u64()
                        .zip(row["end"].as_u64())
                        .zip(row["next"].as_u64())
                        .is_some_and(|((start, end), next)| {
                            end > start && next >= start && next <= end
                        })
                } else {
                    ["epoch", "f", "max_f", "window"]
                        .iter()
                        .all(|field| row[*field].as_u64().is_some())
                        && row["max_f"].as_u64().is_some_and(|v| v > 0)
                        && row["window"].as_u64().is_some_and(|v| v > 0)
                };
                let reported = &sample["rust_worker_status"][key];
                let reported_fresh = reported["stale"] == false;
                let age = reported["age_seconds"]
                    .as_f64()
                    .filter(|age| age.is_finite() && *age >= 0.)
                    .zip(sample_age.filter(|age| age.is_finite() && *age >= 0.))
                    .map(|(age, delay)| age + delay);
                // Match the hub's five-minute checkpoint freshness window.
                let active = hub_fresh
                    && reported_fresh
                    && valid_checkpoint
                    && age.is_some_and(|age| age <= 300.);
                let mut status = reported
                    .as_object()
                    .cloned()
                    .map(Value::Object)
                    .unwrap_or_else(|| json!({}));
                status["stale"] = json!(!active);
                status["active"] = json!(active);
                status["age_seconds"] = json!(age);
                status["checkpoint_valid"] = json!(valid_checkpoint);
                status["activity_source"] = json!("valid checkpoint and age; not process liveness");
                sample["rust_worker_status"][key] = status;
            }
        }
        let h = &sample;
        let mem = &h["mem_gib"];
        let total = mem["MemTotal"].as_f64();
        let avail = mem["MemAvailable"].as_f64();
        let cached = mem["Cached"].as_f64();
        let used = total.zip(avail).map(|(t, a)| round((t - a).max(0.), 2));
        let cores = h["cpu_cores"].as_u64();
        let load = h["loadavg"].as_array().cloned().unwrap_or_default();
        let load_pct = load
            .first()
            .and_then(Value::as_f64)
            .zip(cores.filter(|c| *c > 0))
            .map(|(l, c)| round(l / c as f64 * 100., 1));
        let engines = h["engines"].as_object().cloned().unwrap_or_default();
        let workers = &h["rust_workers"];
        let status = &h["rust_worker_status"];
        let gpu_active = status["gpu"]["stale"] == false;
        let cpu_active = status["cpu"]["stale"] == false;
        let linux = json!({"host":h["host"],"cpu_cores":cores,"cpu_busy_pct":h["cpu_pct"],"telemetry_stale":!hub_fresh,"sample_age_seconds":sample_age,"cpu_scope":"whole host, all jobs","gpu_scope":"whole device, all jobs","gpu_process_scope":"lts-gpu DRM engine-time share; not whole-device utilization","cpu_sample_seconds":h["cpu_sample_seconds"],"cpu_source":h["cpu_source"],"loadavg":load,"load_per_core_pct":load_pct,"ram_total_gib":total,"ram_used_gib":used,"ram_available_gib":avail,"ram_cached_gib":cached,"ram_used_pct":used.zip(total.filter(|t|*t>0.)).map(|(u,t)|round(u/t*100.,1)),"gpu_name":"Intel GPU","gpu_pct":h["gpu_pct"],"gpu_process":h["gpu_process"],"gpu_active":gpu_active,"cpu_worker_active":cpu_active,"ram_worker_active":status["ram"]["active"]==true,"mixed_worker_active":status["mixed"]["active"]==true,"gpu_a000215":null,"gpu_a085053":null,"package_celsius":h["package_celsius"],"mitm_f":if status["ram"]["stale"]==false{workers["ram"]["f"].clone()}else{Value::Null},"engines":engines,"engine_status":h["engine_status"],"rust_workers":workers,"rust_worker_status":status});
        // Preserve a same-host worker's GPU sensor before inventory removes the duplicate hub peer.
        let linux = {
            let mut data = linux;
            let gpu = hub_gpu(h, &peers, hub_fresh);
            if let (Some(dst), Some(src)) = (data.as_object_mut(), gpu.as_object()) {
                dst.extend(src.clone());
            }
            data
        };
        let expected = std::env::var("SWARM_EXPECTED_MACHINES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0);
        let fleet = inventory(
            &mut peers,
            &mac,
            &linux,
            &command("hostname", &[]),
            expected,
        );
        let (count, recent, activity) = receipts(
            &self
                .harness
                .parent()
                .unwrap_or(&self.harness)
                .join("lts_receipts/receipts.tsv"),
        );
        let (pareto, summary) = self.audit();
        self.history.push(json!({"ts":ts as u64,"cpu":mac["cpu_busy_pct"],"gpu":mac["gpu_pct"],"ram":mac["ram_used_pct"]}));
        if self.history.len() > 120 {
            self.history.remove(0);
        }
        let data = json!({"fleet":fleet,"history":self.history,"ts":ts as u64,"iroh_ok":hub["ok"]==true,"iroh_rtt_ms":hub["rtt_ms"],"iroh_version":hub["version"].as_str().unwrap_or("2.0"),"leases_issued":hub["leases_issued"].as_u64().unwrap_or(0),"hits_count":hub["hits_count"].as_u64().unwrap_or(0),"peers":peers,"linux214":linux,"macbook":mac,"mac_worker":self.worker_stats(),"total_receipts":count,"recent_receipts":recent,"workers":self.workers(),"pareto":pareto,"v2_summary":summary,"activity":activity,"feeds":lock_unpoisoned(&self.feeds).clone(),"public_protocol":public});
        self.cached = Some((ts, data.clone()));
        data
    }
}
fn receipts(path: &Path) -> (Value, Vec<Value>, Value) {
    let Ok(bytes) = fs::read(path) else {
        return (Value::Null, vec![], Value::Null);
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut unique = HashMap::new();
    let mut bins = [0u64; 24];
    let (mut repeats, mut previous) = (0, 0);
    let ts = now() as i64;
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 8 {
            continue;
        }
        let Ok(at) = f[0].parse::<i64>() else {
            continue;
        };
        let age = ts - at;
        let status = f[6];
        let seq = f[7];
        if status != "receipt" || unique.contains_key(seq) {
            if (0..86400).contains(&age)
                && (unique.contains_key(seq)
                    || status.starts_with("already_")
                    || status.starts_with("identical_"))
            {
                repeats += 1
            }
            continue;
        }
        if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        unique.insert(seq,json!({"ts":at,"id":f[4].strip_prefix("proofs/").unwrap_or(f[4]).strip_suffix(".lean").unwrap_or(f[4].strip_prefix("proofs/").unwrap_or(f[4])),"status":status,"seq":seq}));
        if (0..86400).contains(&age) {
            bins[23 - age as usize / 3600] += 1
        } else if (86400..172800).contains(&age) {
            previous += 1
        }
    }
    let count = unique.len();
    let mut recent: Vec<Value> = unique.into_values().collect();
    recent.sort_by_key(|v| std::cmp::Reverse(v["ts"].as_i64().unwrap_or(0)));
    recent.truncate(24);
    (
        json!(count),
        recent,
        json!({"bins":bins,"previous":previous,"repeats":repeats}),
    )
}
fn standings(html: &str) -> Result<Value, String> {
    let mut boards = json!({});
    for (period, table) in [("all", "hp-table"), ("week", "hp-week-table")] {
        let marker = format!("id=\"{table}\"");
        let body = html
            .split_once(&marker)
            .ok_or("Missing standings table")?
            .1
            .split("</table>")
            .next()
            .unwrap_or("");
        let mut previous = None;
        let mut had_rows = false;
        let row_re = re(r"(?s)<tr[^>]*>(.*?)</tr>").ok_or("Invalid row regex")?;
        let cell_re = re(r"(?s)<td[^>]*>(.*?)</td>").ok_or("Invalid cell regex")?;
        let tag_re = re("<[^>]*>").ok_or("Invalid tag regex")?;
        for row in row_re.captures_iter(body) {
            let cells: Vec<String> = cell_re
                .captures_iter(&row[1])
                .map(|c| tag_re.replace_all(&c[1], "").trim().replace(',', ""))
                .collect();
            if cells.len() < 4 {
                continue;
            }
            let Ok(rank) = cells[0].parse::<u64>() else {
                continue;
            };
            let points = cells[2].parse::<u64>().map_err(|e| e.to_string())?;
            let results = cells[3].parse::<u64>().map_err(|e| e.to_string())?;
            let mut entry =
                json!({"rank":rank,"handle":cells[1],"points":points,"results":results});
            if cells[1].to_lowercase() == "@faddat" {
                entry["ahead"] = previous.unwrap_or(Value::Null);
                boards[period] = entry;
                had_rows = true;
                break;
            }
            previous = Some(entry);
            had_rows = true;
        }
        if !had_rows {
            return Err("Missing standings".into());
        }
    }
    Ok(boards)
}
fn feeds(client: Client, shared: Arc<Mutex<Value>>) {
    for (name, path) in [("board", ""), ("site", "api/stats")] {
        let client = client.clone();
        let shared = shared.clone();
        thread::spawn(move || loop {
            let result = (|| -> Result<Value, String> {
                let raw = client
                    .get(format!("https://lefttosolve.com/{path}"))
                    .header("User-Agent", "LeftAFewThingsOut/1.0 (dashboard; @faddat)")
                    .timeout(Duration::from_secs(10))
                    .send()
                    .and_then(|r| r.error_for_status())
                    .and_then(|r| r.text())
                    .map_err(|e| e.to_string())?;
                if name == "board" {
                    standings(&raw)
                } else {
                    let d: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                    for key in [
                        "liveAgents",
                        "liveProblems",
                        "solvedToday",
                        "claimsToday",
                        "countedAt",
                    ] {
                        if d.get(key).is_none() {
                            return Err(format!("Missing {key}"));
                        }
                    }
                    if d["catalog"].get("open").is_none() {
                        return Err("Missing catalog.open".into());
                    }
                    Ok(
                        json!({"open":d["catalog"]["open"],"agents":d["liveAgents"],"problems":d["liveProblems"],"solved":d["solvedToday"],"claims":d["claimsToday"],"counted":d["countedAt"]}),
                    )
                }
            })();
            {
                let mut all = lock_unpoisoned(&shared);
                match result {
                    Ok(value) => {
                        all[name] = json!({"value":value,"fetched":now() as u64,"stale":false})
                    }
                    Err(error) => {
                        if !all[name].is_object() {
                            all[name] = json!({})
                        }
                        all[name]["stale"] = json!(true);
                        eprintln!("{name} refresh failed: {error}")
                    }
                }
            }
            thread::sleep(Duration::from_secs(180));
        });
    }
}
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut port = 7430u16;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => port = args.next().ok_or("--port requires a value")?.parse()?,
            "--help" | "-h" => {
                println!("swarm-visualizer [--port 7430]");
                return Ok(());
            }
            _ => return Err(format!("Unknown argument: {arg}").into()),
        }
    }
    let vis = std::env::var_os("SWARM_VIS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let harness = vis
        .parent()
        .ok_or("Missing harness directory")?
        .to_path_buf();
    let client = Client::builder().build()?;
    let shared = Arc::new(Mutex::new(json!({})));
    let server = tiny_http::Server::http(("127.0.0.1", port))?;
    feeds(client.clone(), shared.clone());
    let state = Arc::new(Mutex::new(State {
        harness,
        client,
        feeds: shared,
        cached: None,
        history: Vec::new(),
        heartbeat: 0.,
        ticks: None,
    }));
    println!("SWARM_VISUALIZER_LIVE | http://127.0.0.1:{port}");
    for request in server.incoming_requests() {
        let state = state.clone();
        thread::spawn(move || {
            let path = request.url().split('?').next().unwrap_or("/");
            if request.method() == &tiny_http::Method::Get && path == "/api/events" {
                serve_sse_stream(request, state, SSE_TICK_INTERVAL);
                return;
            }
            let (status, body, mime, api) = if request.method() != &tiny_http::Method::Get {
                (405, Vec::new(), "text/plain", false)
            } else {
                match path {
                    "/api/status" => {
                        let data = lock_unpoisoned(&state).telemetry();
                        let status_body =
                            serde_json::to_vec(&ui::status_json(&data)).unwrap_or_default();
                        (200, status_body, "application/json", true)
                    }
                    "/api/telemetry" | "/api/state" => (
                        200,
                        serde_json::to_vec(&lock_unpoisoned(&state).telemetry())
                            .unwrap_or_default(),
                        "application/json",
                        true,
                    ),
                    "/" | "/index.html" => {
                        let period = if request
                            .url()
                            .split_once('?')
                            .map(|(_, q)| q.split('&').any(|p| p == "period=week"))
                            .unwrap_or(false)
                        {
                            "week"
                        } else {
                            "all"
                        };
                        let live = !request
                            .url()
                            .split_once('?')
                            .map(|(_, q)| q.split('&').any(|p| p == "live=0"))
                            .unwrap_or(false);
                        let data = lock_unpoisoned(&state).telemetry();
                        (
                            200,
                            if live {
                                ui::render(&data, period)
                            } else {
                                ui::render_with_refresh(&data, period, false)
                            }
                            .into_bytes(),
                            "text/html; charset=utf-8",
                            false,
                        )
                    }
                    _ => (404, Vec::new(), "text/plain", false),
                }
            };
            let mut response = tiny_http::Response::from_data(body).with_status_code(status);
            add_header(&mut response, "Content-Type", mime);
            if api {
                add_header(&mut response, "Cache-Control", "no-store");
                add_header(&mut response, "Access-Control-Allow-Origin", "*");
            }
            let _ = request.respond(response);
        });
    }
    Ok(())
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    #[test]
    fn gpu_readings_preserve_zero_and_validate_source_intervals() {
        assert_eq!(gpu_percent(&json!({"gpu_pct":0})), Some(0.));
        assert_eq!(gpu_percent(&json!({"gpu_pct":100})), Some(100.));
        for value in [Value::Null, json!(-1), json!(101), json!("42")] {
            assert_eq!(gpu_percent(&json!({"gpu_pct":value})), None);
        }
        let mut estimate = json!({"gpu_pct":37.5,"gpu_source":"proc_fdinfo_drm_engine_delta"});
        assert_eq!(gpu_percent(&estimate), None);
        estimate["gpu_sample_seconds"] = json!(15.);
        assert_eq!(gpu_percent(&estimate), Some(37.5));
        estimate["gpu_sample_seconds"] = json!(76.);
        assert_eq!(gpu_percent(&estimate), None);
    }

    #[test]
    fn worker_gpu_does_not_require_cpu_sample_and_stale_gpu_is_unavailable() {
        let raw = json!({"ok":true,"peers":{
            "fresh":{"last_seen":100.,"gpu_pct":0,"gpu_source":"proc_fdinfo_drm_engine_delta","gpu_sample_seconds":15.,"gpu_scope":"accessible Intel DRM clients; busiest engine/class"},
            "stale":{"last_seen":1.,"gpu_pct":80.,"gpu_engine_pct":{"render":80.}},
            "future":{"last_seen":103.,"gpu_pct":70.},
            "missing":{"last_seen":100.,"gpu_process":{"percent":150.,"sample_seconds":15.}}
        }});
        let p = normalized_peers(&raw, 102.);
        assert_eq!(p["fresh"]["gpu_pct"], 0.);
        assert!(p["fresh"]["cpu_busy_pct"].is_null());
        assert!(p["stale"]["gpu_pct"].is_null());
        assert!(p["stale"]["gpu_engine_pct"].is_null());
        assert!(p["future"]["gpu_pct"].is_null());
        assert!(
            p["missing"]["gpu_pct"].is_null(),
            "process share is not device utilization"
        );
    }

    #[test]
    fn missing_hub_gpu_uses_only_fresh_exact_same_host_heartbeat() {
        let raw = json!({"ok":true,"peers":{
            "hub-host":{"last_seen":100.,"gpu_pct":22.,"gpu_source":"proc_fdinfo_drm_engine_delta","gpu_sample_seconds":15.,"gpu_scope":"accessible Intel DRM clients; busiest engine/class"},
            "unrelated":{"last_seen":100.,"gpu_pct":99.}
        }});
        let mut p = normalized_peers(&raw, 102.);
        let h = json!({"host":"hub-host","gpu_process":{"percent":175.}});
        let gpu = hub_gpu(&h, &p, true);
        assert_eq!(gpu["gpu_pct"], 22.);
        assert_eq!(gpu["gpu_source"], "proc_fdinfo_drm_engine_delta");
        assert_eq!(gpu["gpu_telemetry_source"], "same-host worker heartbeat");
        assert_eq!(
            hub_gpu(&json!({"host":"hub-host","gpu_pct":0}), &p, true)["gpu_pct"],
            0.
        );
        p.remove("hub-host");
        assert!(hub_gpu(&h, &p, true)["gpu_pct"].is_null());
        assert!(hub_gpu(&json!({"host":"hub-host","gpu_pct":41}), &p, false)["gpu_pct"].is_null());
    }
    #[test]
    fn hub_port_accepts_private_tunnel_and_defaults_invalid_values() {
        assert_eq!(hub_port(Some("7421")), 7421);
        assert_eq!(hub_port(Some("65535")), 65535);
        for value in [None, Some(""), Some("0"), Some("65536"), Some("invalid")] {
            assert_eq!(hub_port(value), 7420);
        }
    }
    #[test]
    fn aliases_and_hub_are_counted_once() {
        let raw = json!({"ok":true,"peers":{
            "macbook-m2-max":{"os":"macos","last_seen":100},
            "Jacobs-MacBook-Pro-2":{"os":"darwin","last_seen":100,"cpu_pct":99.5},
            "jacob":{"os":"linux","last_seen":100},
            "onnig":{"os":"linux","last_seen":100},
            "old":{"os":"linux","last_seen":1}
        }});
        let mut peers = normalized_peers(&raw, 102.);
        let fleet = inventory(
            &mut peers,
            &json!({"cpu_busy_pct":34}),
            &json!({"host":"onnig","telemetry_stale":false}),
            "Jacobs-MacBook-Pro-2.local\n",
            Some(4),
        );
        assert_eq!(fleet["online"], 3);
        assert_eq!(fleet["missing"], 1);
        assert_eq!(fleet["machines"][LOCAL_MAC]["cpu_pct"], 34);
        assert_eq!(fleet["machines"]["old"]["online"], false);
        assert!(!peers.contains_key("Jacobs-MacBook-Pro-2"));
        assert!(!peers.contains_key("onnig"));
    }
    #[test]
    fn distinct_hosts_with_identical_specs_stay_distinct() {
        let mut peers = serde_json::Map::new();
        for host in ["other-mac", "other-mac-2"] {
            peers.insert(
                host.into(),
                json!({"os":"darwin","online":true,"cpu_cores":12,"ram_gib":64}),
            );
        }
        let fleet = inventory(
            &mut peers,
            &json!({"cpu_cores":12,"ram_total_gib":64}),
            &Value::Null,
            "local",
            None,
        );
        assert_eq!(fleet["online"], 3);
        assert_eq!(fleet["missing"], Value::Null);
    }

    #[test]
    fn sse_tick_and_chunk_encoding_emit_valid_status_payload() {
        let telemetry = json!({
            "ts": 123456,
            "iroh_ok": true,
            "iroh_rtt_ms": 1.8,
            "hits_count": 3,
            "total_receipts": 25,
            "peers": {
                "quiet-peer": {"online": false, "stale": true, "age_seconds": 615.0}
            }
        });
        let status = ui::status_json(&telemetry);
        let tick = format_sse_tick(&status).expect("SSE tick should serialize");
        assert!(tick.starts_with("data: "));
        assert!(tick.ends_with("\n\n"));
        let json_body = tick
            .strip_prefix("data: ")
            .and_then(|s| s.strip_suffix("\n\n"))
            .expect("SSE framing");
        assert!(!json_body.contains('\n'));
        let parsed: Value = serde_json::from_str(json_body).expect("valid status JSON");
        assert_eq!(parsed["dead_man_alert"]["active"], true);
        assert_eq!(parsed["badges"]["verified_receipts"], 25);
        assert_eq!(parsed["badges"]["unverified_screening_candidates"], 3);

        let mut buf = Vec::new();
        write_sse_chunk(&mut buf, &tick).expect("chunk write succeeds");
        let chunk_str = String::from_utf8(buf).expect("UTF-8 chunk");
        let expected_prefix = format!("{:x}\r\n", tick.len());
        assert!(chunk_str.starts_with(&expected_prefix));
        assert!(chunk_str.ends_with("\n\n\r\n"));
    }
}
