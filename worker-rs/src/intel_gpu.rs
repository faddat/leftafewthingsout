//! Accessible-client Intel DRM engine busy time, not whole-device utilization.
//! ABI: https://www.kernel.org/doc/html/latest/gpu/drm-usage-stats.html
use std::{collections::BTreeMap, fs, path::Path, time::Instant};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ClientId(String, String, u64);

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
    if device.is_empty() {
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
    (!engines.is_empty()).then(|| (ClientId(driver.into(), device.into(), id), engines))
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

#[derive(Default)]
pub struct Sampler {
    previous: Option<(Instant, Snapshot)>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Reading {
    pub pct: Option<f64>,
    pub seconds: Option<f64>,
    pub clients: usize,
    pub engines: BTreeMap<String, f64>,
}

impl Sampler {
    pub fn sample(&mut self) -> Reading {
        let snapshot = read_snapshot(Path::new("/proc"));
        self.update(Instant::now(), snapshot)
    }

    fn update(&mut self, at: Instant, mut snapshot: Snapshot) -> Reading {
        let mut reading = Reading {
            clients: snapshot.len(),
            ..Reading::default()
        };
        if let Some((before, previous)) = &self.previous {
            let seconds = at.saturating_duration_since(*before).as_secs_f64();
            if seconds > 0. && seconds <= 75. {
                let mut comparable = snapshot.len() == previous.len();
                let mut totals = BTreeMap::<String, (u128, u64, bool)>::new();
                for (id, engines) in &mut snapshot {
                    let Some(old) = previous.get(id) else {
                        comparable = false;
                        continue;
                    };
                    comparable &= engines.len() == old.len();
                    for (name, engine) in engines {
                        let Some(old) = old.get(name) else {
                            comparable = false;
                            continue;
                        };
                        let key = format!("{}/{}/{}", id.0, id.1, name);
                        let total = totals.entry(key).or_insert((0, engine.capacity, true));
                        total.2 &= total.1 == engine.capacity && old.capacity == engine.capacity;
                        if let Some(delta) = engine.ns.checked_sub(old.ns) {
                            total.0 += delta as u128;
                        } else {
                            // ABI permits temporary regressions. Retain the high-water mark
                            // until the driver catches up; do not report a false idle zero.
                            engine.ns = old.ns;
                            total.2 = false;
                        }
                    }
                }
                for (key, (ns, capacity, valid)) in totals {
                    comparable &= valid;
                    if valid {
                        let pct =
                            (100. * ns as f64 / (seconds * 1e9 * capacity as f64)).clamp(0., 100.);
                        reading.engines.insert(key, pct);
                    }
                }
                // Churn/reset makes the aggregate unknown, even if another engine is idle.
                if comparable {
                    reading.pct = reading.engines.values().copied().reduce(f64::max);
                }
                reading.seconds = reading.pct.map(|_| seconds);
            }
        }
        self.previous = Some((at, snapshot));
        reading
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(
            std::env::temp_dir().join(format!(
                "lts-drm-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
        );
        fs::create_dir(&root.0).unwrap();
        for process in ["1", "2", "self"] {
            let path = root.0.join(process).join("fdinfo");
            fs::create_dir_all(&path).unwrap();
            fs::write(
                path.join("3"),
                "drm-driver: i915\ndrm-pdev: a\ndrm-client-id: 1\ndrm-engine-render: 100 ns\n",
            )
            .unwrap();
            fs::write(path.join("4"), "pos: 0\nflags: 0100000\n").unwrap();
        }
        // A process without accessible fdinfo is skipped; no counters is unavailable.
        fs::create_dir(root.0.join("3")).unwrap();
        let result = read_snapshot(&root.0);
        assert_eq!(result.len(), 1);
        assert_eq!(result.values().next().unwrap()["render"].ns, 100);
        assert!(read_snapshot(&root.0.join("missing")).is_empty());
    }

    #[test]
    fn rejects_unsupported_or_malformed_counters() {
        for text in [
            "",
            "drm-driver: amdgpu\ndrm-client-id: 1\ndrm-pdev: a\ndrm-engine-render: 1 ns",
            "drm-driver: i915\ndrm-client-id: 1\ndrm-engine-render: 1 ns",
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
