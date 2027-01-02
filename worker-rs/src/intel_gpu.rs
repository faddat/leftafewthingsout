//! Accessible-client Intel DRM engine busy time, not whole-device utilization.
//! ABI: https://www.kernel.org/doc/html/latest/gpu/drm-usage-stats.html
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Instant,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct DeviceKey {
    pub driver: String,
    pub pdev: String,
}

impl DeviceKey {
    pub fn new(driver: impl Into<String>, pdev: impl Into<String>) -> Self {
        Self {
            driver: driver.into(),
            pdev: pdev.into(),
        }
    }

    pub fn canonical_id(&self) -> String {
        format!("{}/{}", self.driver, self.pdev)
    }

    pub fn engine_key(&self, engine: &str) -> String {
        format!("{}/{}/{}", self.driver, self.pdev, engine)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ClientId {
    device: DeviceKey,
    id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct EngineKey {
    device: DeviceKey,
    engine: String,
}

#[derive(Clone, Debug)]
struct Engine {
    ns: u64,
    capacity: u64,
}

type Engines = BTreeMap<String, Engine>;
type Snapshot = BTreeMap<ClientId, Engines>;

fn parse_fdinfo(text: &str) -> Option<(ClientId, Engines)> {
    let fields: BTreeMap<_, _> = text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect();
    let driver = *fields.get("drm-driver")?;
    if !matches!(driver, "i915" | "xe") {
        return None;
    }
    let id = fields.get("drm-client-id")?.parse().ok()?;
    // Intel devices are PCI; require device identity to avoid cross-GPU collisions.
    let device = *fields.get("drm-pdev")?;
    if device.is_empty() || device.chars().any(char::is_whitespace) {
        return None;
    }
    let mut engines = Engines::new();
    for (key, value) in &fields {
        let Some(name) = key.strip_prefix("drm-engine-") else {
            continue;
        };
        if name.is_empty() || name.starts_with("capacity-") {
            continue;
        }
        let mut parts = value.split_whitespace();
        let Some(ns) = parts.next().and_then(|v| v.parse().ok()) else {
            continue;
        };
        if parts.next() != Some("ns") || parts.next().is_some() {
            continue;
        }
        let capacity = match fields.get(format!("drm-engine-capacity-{name}").as_str()) {
            Some(value) => match value.parse::<u64>() {
                Ok(capacity) if capacity > 0 => capacity,
                _ => continue,
            },
            None => 1,
        };
        engines.insert(name.to_owned(), Engine { ns, capacity });
    }
    (!engines.is_empty()).then(|| {
        (
            ClientId {
                device: DeviceKey::new(driver, device),
                id,
            },
            engines,
        )
    })
}

fn insert_client(snapshot: &mut Snapshot, id: ClientId, engines: Engines) {
    let existing = snapshot.entry(id).or_default();
    for (name, engine) in engines {
        existing
            .entry(name)
            .and_modify(|previous| {
                // Shared/inherited descriptors may be observed at different instants.
                previous.ns = previous.ns.max(engine.ns);
                previous.capacity = previous.capacity.max(engine.capacity);
            })
            .or_insert(engine);
    }
}

fn read_snapshot(proc_root: &Path) -> Snapshot {
    let mut snapshot = Snapshot::new();
    let Ok(processes) = fs::read_dir(proc_root) else {
        return snapshot;
    };
    for process in processes.flatten() {
        if process
            .file_name()
            .to_string_lossy()
            .parse::<u32>()
            .is_err()
        {
            continue;
        }
        let Ok(fds) = fs::read_dir(process.path().join("fdinfo")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Some((id, engines)) = fs::read_to_string(fd.path())
                .ok()
                .and_then(|text| parse_fdinfo(&text))
            {
                insert_client(&mut snapshot, id, engines);
            }
        }
    }
    snapshot
}

fn init_device_summaries(snapshot: &Snapshot) -> BTreeMap<DeviceKey, DeviceSummary> {
    let mut summaries = BTreeMap::<DeviceKey, DeviceSummary>::new();
    for client_id in snapshot.keys() {
        let summary = summaries
            .entry(client_id.device.clone())
            .or_insert_with(|| DeviceSummary {
                driver: client_id.device.driver.clone(),
                pdev: client_id.device.pdev.clone(),
                clients: 0,
                pct: None,
                engines: BTreeMap::new(),
            });
        summary.clients += 1;
    }
    summaries
}

#[derive(Default)]
pub struct Sampler {
    previous: Option<(Instant, Snapshot)>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DeviceSummary {
    pub driver: String,
    pub pdev: String,
    pub clients: usize,
    pub pct: Option<f64>,
    #[serde(default)]
    pub engines: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Reading {
    pub pct: Option<f64>,
    pub seconds: Option<f64>,
    pub clients: usize,
    pub engines: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub devices: BTreeMap<String, DeviceSummary>,
}

impl Reading {
    #[allow(dead_code)]
    pub fn device(&self, driver: &str, pdev: &str) -> Option<&DeviceSummary> {
        let key = DeviceKey::new(driver, pdev).canonical_id();
        self.devices.get(&key)
    }
}

impl Sampler {
    #[allow(dead_code)]
    pub fn sample(&mut self) -> Reading {
        self.sample_proc(Path::new("/proc"))
    }

    #[allow(dead_code)]
    pub fn sample_proc(&mut self, proc_root: &Path) -> Reading {
        let snapshot = read_snapshot(proc_root);
        self.update(Instant::now(), snapshot)
    }

    fn update(&mut self, at: Instant, mut snapshot: Snapshot) -> Reading {
        let mut device_summaries = init_device_summaries(&snapshot);
        let mut reading = Reading {
            clients: snapshot.len(),
            ..Reading::default()
        };
        if let Some((before, previous)) = &self.previous {
            let seconds = at.saturating_duration_since(*before).as_secs_f64();
            if seconds > 0. && seconds <= 75. {
                let mut prev_clients_per_device = BTreeMap::<DeviceKey, usize>::new();
                for client_id in previous.keys() {
                    *prev_clients_per_device
                        .entry(client_id.device.clone())
                        .or_insert(0) += 1;
                }
                let mut device_comparable = BTreeMap::<DeviceKey, bool>::new();
                let mut device_client_churn = BTreeSet::<DeviceKey>::new();
                for (device_key, summary) in &device_summaries {
                    let same_count = prev_clients_per_device
                        .get(device_key)
                        .copied()
                        .unwrap_or(0)
                        == summary.clients;
                    device_comparable.insert(device_key.clone(), same_count);
                    if !same_count {
                        device_client_churn.insert(device_key.clone());
                    }
                }

                let mut comparable = snapshot.len() == previous.len();
                let mut totals = BTreeMap::<EngineKey, (u128, u64, bool)>::new();
                for (id, engines) in &mut snapshot {
                    let Some(old) = previous.get(id) else {
                        comparable = false;
                        if let Some(flag) = device_comparable.get_mut(&id.device) {
                            *flag = false;
                        }
                        device_client_churn.insert(id.device.clone());
                        continue;
                    };
                    if engines.len() != old.len() {
                        comparable = false;
                        if let Some(flag) = device_comparable.get_mut(&id.device) {
                            *flag = false;
                        }
                        device_client_churn.insert(id.device.clone());
                    }
                    for (name, engine) in engines {
                        let Some(old_engine) = old.get(name) else {
                            comparable = false;
                            if let Some(flag) = device_comparable.get_mut(&id.device) {
                                *flag = false;
                            }
                            device_client_churn.insert(id.device.clone());
                            continue;
                        };
                        let key = EngineKey {
                            device: id.device.clone(),
                            engine: name.clone(),
                        };
                        let total = totals.entry(key).or_insert((0, engine.capacity, true));
                        total.2 &=
                            total.1 == engine.capacity && old_engine.capacity == engine.capacity;
                        if let Some(delta) = engine.ns.checked_sub(old_engine.ns) {
                            total.0 = total.0.saturating_add(delta as u128);
                        } else {
                            // ABI permits temporary regressions. Retain the high-water mark
                            // until the driver catches up; do not report a false idle zero.
                            engine.ns = old_engine.ns;
                            total.2 = false;
                        }
                    }
                }
                for (key, (ns, capacity, valid)) in totals {
                    comparable &= valid;
                    if !valid {
                        if let Some(flag) = device_comparable.get_mut(&key.device) {
                            *flag = false;
                        }
                        continue;
                    }
                    let denom = seconds * 1e9 * capacity as f64;
                    if denom > 0.0 && denom.is_finite() {
                        let pct = (100. * ns as f64 / denom).clamp(0., 100.);
                        reading
                            .engines
                            .insert(key.device.engine_key(&key.engine), pct);
                        if !device_client_churn.contains(&key.device) {
                            if let Some(summary) = device_summaries.get_mut(&key.device) {
                                summary.engines.insert(key.engine, pct);
                            }
                        }
                    }
                }
                for (device_key, summary) in &mut device_summaries {
                    if device_comparable.get(device_key).copied().unwrap_or(false) {
                        summary.pct = summary.engines.values().copied().reduce(f64::max);
                    } else {
                        summary.pct = None;
                    }
                }
                // Churn/reset makes the aggregate unknown, even if another engine is idle.
                if comparable {
                    reading.pct = reading.engines.values().copied().reduce(f64::max);
                }
                reading.seconds = reading.pct.map(|_| seconds);
            }
        }
        for (device_key, summary) in device_summaries {
            reading.devices.insert(device_key.canonical_id(), summary);
        }
        self.previous = Some((at, snapshot));
        reading
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "lts-drm-{label}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn client(device: &str, id: u64, ns: u64, capacity: u64) -> (ClientId, Engines) {
        parse_fdinfo(&format!("drm-driver: i915\ndrm-pdev: {device}\ndrm-client-id: {id}\ndrm-engine-render: {ns} ns\ndrm-engine-capacity-render: {capacity}\n")).unwrap()
    }

    fn snapshot(rows: &[(&str, u64, u64, u64)]) -> Snapshot {
        let mut result = Snapshot::new();
        for &(device, id, ns, capacity) in rows {
            let (id, engines) = client(device, id, ns, capacity);
            insert_client(&mut result, id, engines);
        }
        result
    }

    fn write_fdinfo(root: &Path, pid: &str, fd: &str, contents: &str) {
        let dir = root.join(pid).join("fdinfo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(fd), contents).unwrap();
    }

    #[test]
    fn deduplicates_shared_clients_and_keeps_devices_separate() {
        let mut sampler = Sampler::default();
        let at = Instant::now();
        assert!(sampler
            .update(
                at,
                snapshot(&[("a", 1, 0, 2), ("a", 2, 0, 2), ("b", 1, 0, 1)])
            )
            .pct
            .is_none());
        let reading = sampler.update(
            at + Duration::from_secs(1),
            snapshot(&[
                ("a", 1, 400_000_000, 2),
                ("a", 1, 500_000_000, 2),
                ("a", 2, 500_000_000, 2),
                ("b", 1, 250_000_000, 1),
            ]),
        );
        assert_eq!(reading.clients, 3);
        assert_eq!(reading.engines["i915/a/render"], 50.);
        assert_eq!(reading.engines["i915/b/render"], 25.);
        assert_eq!(reading.pct, Some(50.));
        assert_eq!(reading.devices.len(), 2);
        let dev_a = reading.device("i915", "a").unwrap();
        assert_eq!(dev_a.clients, 2);
        assert_eq!(dev_a.pct, Some(50.));
        assert_eq!(dev_a.engines["render"], 50.);
        let dev_b = reading.device("i915", "b").unwrap();
        assert_eq!(dev_b.clients, 1);
        assert_eq!(dev_b.pct, Some(25.));
        assert_eq!(dev_b.engines["render"], 25.);
    }

    #[test]
    fn idle_missing_reset_and_stale_samples_are_distinct() {
        let mut sampler = Sampler::default();
        let at = Instant::now();
        let mut tick = |seconds, ns| {
            sampler.update(
                at + Duration::from_secs(seconds),
                snapshot(&[("a", 1, ns, 1)]),
            )
        };
        assert!(tick(0, 100).pct.is_none());
        assert_eq!(tick(1, 100).pct, Some(0.));
        assert!(tick(2, 50).pct.is_none());
        assert!(tick(3, 75).pct.is_none());
        assert_eq!(tick(4, 100).pct, Some(0.));
        assert!(tick(100, 200).pct.is_none());
        assert!(sampler
            .update(at + Duration::from_secs(101), Snapshot::new())
            .pct
            .is_none());
        assert!(sampler
            .update(at + Duration::from_secs(102), snapshot(&[("a", 1, 500, 1)]))
            .pct
            .is_none());
    }

    #[test]
    fn churn_and_capacity_changes_do_not_report_false_idle() {
        let mut sampler = Sampler::default();
        let at = Instant::now();
        sampler.update(at, snapshot(&[("a", 1, 0, 1)]));
        assert!(sampler
            .update(
                at + Duration::from_secs(1),
                snapshot(&[("a", 1, 0, 1), ("a", 2, 100, 1)])
            )
            .pct
            .is_none());
        assert!(sampler
            .update(at + Duration::from_secs(2), snapshot(&[("a", 1, 0, 1)]))
            .pct
            .is_none());
        assert!(sampler
            .update(at + Duration::from_secs(3), snapshot(&[("a", 1, 0, 2)]))
            .pct
            .is_none());
        assert_eq!(
            sampler
                .update(at + Duration::from_secs(4), snapshot(&[("a", 1, 0, 2)]))
                .pct,
            Some(0.)
        );
    }

    #[test]
    fn proc_fixture_scans_numeric_processes_and_deduplicates_fds() {
        let root = TempDir::new("proc-fixture");
        for process in ["1", "2", "self"] {
            write_fdinfo(
                &root.0,
                process,
                "3",
                "drm-driver: i915\ndrm-pdev: a\ndrm-client-id: 1\ndrm-engine-render: 100 ns\n",
            );
            write_fdinfo(&root.0, process, "4", "pos: 0\nflags: 0100000\n");
        }
        // A process without accessible fdinfo is skipped; no counters is unavailable.
        fs::create_dir(root.0.join("3")).unwrap();
        let result = read_snapshot(&root.0);
        assert_eq!(result.len(), 1);
        assert_eq!(result.values().next().unwrap()["render"].ns, 100);
        assert!(read_snapshot(&root.0.join("missing")).is_empty());
    }

    #[test]
    fn multi_gpu_distinct_drivers_pdevs_and_engines_aggregate_per_device() {
        let mut sampler = Sampler::default();
        let at = Instant::now();

        let make_snap = |igpu_render: u64, igpu_video: u64, dgpu_render: u64, dgpu_compute: u64| {
            let mut snap = Snapshot::new();
            let (id1, eng1) = parse_fdinfo(&format!(
                "drm-driver: i915\n\
                 drm-pdev: 0000:00:02.0\n\
                 drm-client-id: 1\n\
                 drm-engine-render: {igpu_render} ns\n\
                 drm-engine-video: {igpu_video} ns\n"
            ))
            .unwrap();
            let (id2, eng2) = parse_fdinfo(&format!(
                "drm-driver: xe\n\
                 drm-pdev: 0000:03:00.0\n\
                 drm-client-id: 1\n\
                 drm-engine-render: {dgpu_render} ns\n\
                 drm-engine-compute: {dgpu_compute} ns\n\
                 drm-engine-capacity-compute: 2\n"
            ))
            .unwrap();
            insert_client(&mut snap, id1, eng1);
            insert_client(&mut snap, id2, eng2);
            snap
        };

        let first = sampler.update(at, make_snap(100_000_000, 200_000_000, 0, 0));
        assert!(first.pct.is_none());
        assert_eq!(first.clients, 2);
        assert_eq!(first.devices.len(), 2);
        assert_eq!(first.device("i915", "0000:00:02.0").unwrap().clients, 1);
        assert_eq!(first.device("xe", "0000:03:00.0").unwrap().clients, 1);

        let second = sampler.update(
            at + Duration::from_secs(1),
            make_snap(350_000_000, 800_000_000, 400_000_000, 1_400_000_000),
        );
        assert_eq!(second.clients, 2);
        assert_eq!(second.pct, Some(70.));
        assert_eq!(second.seconds, Some(1.0));
        assert_eq!(second.engines["i915/0000:00:02.0/render"], 25.);
        assert_eq!(second.engines["i915/0000:00:02.0/video"], 60.);
        assert_eq!(second.engines["xe/0000:03:00.0/render"], 40.);
        assert_eq!(second.engines["xe/0000:03:00.0/compute"], 70.);

        let igpu = second.device("i915", "0000:00:02.0").unwrap();
        assert_eq!(igpu.driver, "i915");
        assert_eq!(igpu.pdev, "0000:00:02.0");
        assert_eq!(igpu.clients, 1);
        assert_eq!(igpu.pct, Some(60.));
        assert_eq!(igpu.engines["render"], 25.);
        assert_eq!(igpu.engines["video"], 60.);

        let dgpu = second.device("xe", "0000:03:00.0").unwrap();
        assert_eq!(dgpu.driver, "xe");
        assert_eq!(dgpu.pdev, "0000:03:00.0");
        assert_eq!(dgpu.clients, 1);
        assert_eq!(dgpu.pct, Some(70.));
        assert_eq!(dgpu.engines["render"], 40.);
        assert_eq!(dgpu.engines["compute"], 70.);
    }

    #[test]
    fn multi_gpu_proc_fixture_shared_fds_are_not_double_counted() {
        let root = TempDir::new("multi-gpu-shared-fds");
        let mut sampler = Sampler::default();
        let t0 = Instant::now();

        // Initial snapshot: two processes sharing client 7 on i915/0000:00:02.0,
        // and one process holding two dup'd FDs for client 7 on xe/0000:03:00.0.
        write_fdinfo(
            &root.0,
            "101",
            "3",
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 7\ndrm-engine-render: 100000000 ns\ndrm-engine-copy: 50000000 ns\n",
        );
        write_fdinfo(
            &root.0,
            "102",
            "9",
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 7\ndrm-engine-render: 100000000 ns\ndrm-engine-copy: 50000000 ns\n",
        );
        write_fdinfo(
            &root.0,
            "205",
            "4",
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 7\ndrm-engine-compute: 0 ns\ndrm-engine-capacity-compute: 2\n",
        );
        write_fdinfo(
            &root.0,
            "205",
            "5",
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 7\ndrm-engine-compute: 0 ns\ndrm-engine-capacity-compute: 2\n",
        );
        // Non-Intel GPU and non-numeric /proc/self must be ignored.
        write_fdinfo(
            &root.0,
            "300",
            "3",
            "drm-driver: amdgpu\ndrm-pdev: 0000:06:00.0\ndrm-client-id: 1\ndrm-engine-gfx: 999999999 ns\n",
        );
        write_fdinfo(
            &root.0,
            "self",
            "3",
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 99\ndrm-engine-render: 999999999 ns\n",
        );

        let initial = sampler.update(t0, read_snapshot(&root.0));
        assert_eq!(initial.clients, 2);
        assert!(initial.pct.is_none());

        // Second snapshot (+1s): shared FDs observed at slightly different timestamps must take max, not sum.
        write_fdinfo(
            &root.0,
            "101",
            "3",
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 7\ndrm-engine-render: 500000000 ns\ndrm-engine-copy: 200000000 ns\n",
        );
        write_fdinfo(
            &root.0,
            "102",
            "9",
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 7\ndrm-engine-render: 600000000 ns\ndrm-engine-copy: 250000000 ns\n",
        );
        write_fdinfo(
            &root.0,
            "205",
            "4",
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 7\ndrm-engine-compute: 750000000 ns\ndrm-engine-capacity-compute: 2\n",
        );
        write_fdinfo(
            &root.0,
            "205",
            "5",
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 7\ndrm-engine-compute: 800000000 ns\ndrm-engine-capacity-compute: 2\n",
        );

        let reading = sampler.update(t0 + Duration::from_secs(1), read_snapshot(&root.0));
        assert_eq!(reading.clients, 2);
        assert_eq!(reading.pct, Some(50.));

        let igpu = reading.device("i915", "0000:00:02.0").unwrap();
        assert_eq!(igpu.clients, 1);
        assert_eq!(igpu.engines["render"], 50.);
        assert_eq!(igpu.engines["copy"], 20.);
        assert_eq!(igpu.pct, Some(50.));

        let dgpu = reading.device("xe", "0000:03:00.0").unwrap();
        assert_eq!(dgpu.clients, 1);
        assert_eq!(dgpu.engines["compute"], 40.);
        assert_eq!(dgpu.pct, Some(40.));

        // Also verify sample_proc runs cleanly against the fixture without panicking.
        let mut proc_sampler = Sampler::default();
        let proc_reading = proc_sampler.sample_proc(&root.0);
        assert_eq!(proc_reading.clients, 2);
        assert_eq!(proc_reading.devices.len(), 2);
    }

    #[test]
    fn multi_gpu_churn_on_one_device_isolates_per_device_summary_and_guards_global_pct() {
        let mut sampler = Sampler::default();
        let at = Instant::now();

        let mut first = Snapshot::new();
        let (a1, a1_eng) = parse_fdinfo(
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 1\ndrm-engine-render: 0 ns\n",
        )
        .unwrap();
        let (b1, b1_eng) = parse_fdinfo(
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 1\ndrm-engine-compute: 0 ns\n",
        )
        .unwrap();
        insert_client(&mut first, a1, a1_eng);
        insert_client(&mut first, b1, b1_eng);
        sampler.update(at, first);

        // Device A remains stable at 30%; Device B gets a newly spawned client 2.
        let mut second = Snapshot::new();
        let (a1, a1_eng) = parse_fdinfo(
            "drm-driver: i915\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 1\ndrm-engine-render: 300000000 ns\n",
        )
        .unwrap();
        let (b1, b1_eng) = parse_fdinfo(
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 1\ndrm-engine-compute: 100000000 ns\n",
        )
        .unwrap();
        let (b2, b2_eng) = parse_fdinfo(
            "drm-driver: xe\ndrm-pdev: 0000:03:00.0\ndrm-client-id: 2\ndrm-engine-compute: 200000000 ns\n",
        )
        .unwrap();
        insert_client(&mut second, a1, a1_eng);
        insert_client(&mut second, b1, b1_eng);
        insert_client(&mut second, b2, b2_eng);

        let reading = sampler.update(at + Duration::from_secs(1), second);
        // Global aggregate must remain None during cross-device client churn.
        assert!(reading.pct.is_none());
        assert!(reading.seconds.is_none());
        assert_eq!(reading.clients, 3);

        // Stable device A still reports an accurate per-device summary.
        let dev_a = reading.device("i915", "0000:00:02.0").unwrap();
        assert_eq!(dev_a.clients, 1);
        assert_eq!(dev_a.pct, Some(30.));
        assert_eq!(dev_a.engines["render"], 30.);

        // Churning device B suppresses partial engine totals and marks pct None.
        let dev_b = reading.device("xe", "0000:03:00.0").unwrap();
        assert_eq!(dev_b.clients, 2);
        assert!(dev_b.pct.is_none());
        assert!(dev_b.engines.is_empty());
    }

    #[test]
    fn reading_serde_roundtrip_and_legacy_deserialization() {
        let legacy = r#"{"pct":42.5,"seconds":5.0,"clients":1,"engines":{"i915/0000:00:02.0/render":42.5}}"#;
        let parsed: Reading = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.pct, Some(42.5));
        assert!(parsed.devices.is_empty());

        let mut reading = parsed;
        reading.devices.insert(
            "i915/0000:00:02.0".to_string(),
            DeviceSummary {
                driver: "i915".to_string(),
                pdev: "0000:00:02.0".to_string(),
                clients: 1,
                pct: Some(42.5),
                engines: BTreeMap::from([("render".to_string(), 42.5)]),
            },
        );
        let serialized = serde_json::to_string(&reading).unwrap();
        let roundtripped: Reading = serde_json::from_str(&serialized).unwrap();
        assert_eq!(roundtripped, reading);
    }

    #[test]
    fn rejects_unsupported_or_malformed_counters() {
        for text in [
            "",
            "drm-driver: amdgpu\ndrm-client-id: 1\ndrm-pdev: a\ndrm-engine-render: 1 ns",
            "drm-driver: i915\ndrm-client-id: 1\ndrm-engine-render: 1 ns",
            "drm-driver: i915\ndrm-client-id: 1\ndrm-pdev: bad pdev\ndrm-engine-render: 1 ns",
            "drm-driver: xe\ndrm-client-id: 1\ndrm-pdev: a\ndrm-cycles-render: 1",
        ] {
            assert!(parse_fdinfo(text).is_none());
        }
        for counter in ["1 ms", "-1 ns", "18446744073709551616 ns", "1 ns extra"] {
            assert!(parse_fdinfo(&format!(
                "drm-driver: i915\ndrm-client-id: 1\ndrm-pdev: a\ndrm-engine-render: {counter}"
            ))
            .is_none());
        }
        assert!(parse_fdinfo("drm-driver: i915\ndrm-client-id: 1\ndrm-pdev: a\ndrm-engine-render: 1 ns\ndrm-engine-capacity-render: 0").is_none());
    }
}
