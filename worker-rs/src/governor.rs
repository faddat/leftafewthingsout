//! Opt-in empirical lease concurrency control. Never overrides pressure guards.
//! LTS_AUTOTUNE=1 starts at two lanes (bounded by LTS_THREADS); probes one extra
//! lane after >=3 clean chunks and >=2 seconds. Only keep measurable throughput gains.
use serde_json::{json, Value};
use std::{collections::BTreeMap, env, fs, time::Duration};

pub const CPU_TARGET: f64 = 0.999;

pub fn cpu_ticks() -> Option<(u64, u64)> {
    fs::read_to_string("/proc/stat").ok().and_then(|text| {
        let mut fields = text.lines().next()?.split_whitespace();
        if fields.next()? != "cpu" {
            return None;
        }
        let t = fields
            .take(8)
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        if t.len() < 5 {
            return None;
        }
        Some((
            t.iter().try_fold(0u64, |s, &n| s.checked_add(n))?,
            t[3].checked_add(t[4])?,
        ))
    })
}

fn busy_fraction((t, i): (u64, u64), (total, idle): (u64, u64)) -> Option<f64> {
    let dt = total.checked_sub(t)?;
    let di = idle.checked_sub(i)?;
    (dt > 0 && di <= dt).then(|| (dt - di) as f64 / dt as f64)
}

pub type Counters = BTreeMap<String, u64>;
pub fn package_counters() -> Option<Counters> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut packages = BTreeMap::new();
    for entry in fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .strip_prefix("cpu")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Some(count) =
            fs::read_to_string(entry.path().join("thermal_throttle/package_throttle_count"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        else {
            continue;
        };
        let package = fs::read_to_string(entry.path().join("topology/physical_package_id"))
            .map(|s| s.trim().to_string())
            .unwrap_or(name);
        packages
            .entry(package)
            .and_modify(|old: &mut u64| *old = (*old).max(count))
            .or_insert(count);
    }
    (!packages.is_empty()).then_some(packages)
}

pub struct Governor {
    window_start: Option<(u64, u64)>,
    busy: Option<f64>,
    enabled: bool,
    maximum: usize,
    desired: usize,
    hold: usize,
    baseline: Option<(usize, f64)>,
    window_items: u64,
    window_seconds: f64,
    samples: usize,
    last_cut_sample: Option<std::time::Instant>,
}
impl Governor {
    pub fn new(maximum: usize) -> Self {
        let enabled = env::var("LTS_AUTOTUNE").as_deref() == Ok("1");
        Self {
            window_start: None,
            busy: None,
            enabled,
            maximum,
            desired: if enabled { maximum.min(2) } else { maximum },
            hold: 0,
            baseline: None,
            window_items: 0,
            window_seconds: 0.0,
            samples: 0,
            last_cut_sample: None,
        }
    }
    pub fn threads(&self, safe_budget: usize) -> usize {
        self.desired.min(safe_budget).max(1)
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    fn reset_window(&mut self) {
        self.window_start = None;
        self.window_items = 0;
        self.window_seconds = 0.0;
        self.samples = 0;
    }
    fn decide(&mut self, used: usize, safe_budget: usize, measured: f64) -> &'static str {
        if let Some((previous_lanes, previous_rate)) = self.baseline.take() {
            // At 20+ lanes even ideal scaling can fall short of a fixed 5% hurdle.
            let gain = 0.05_f64.min(0.5 / previous_lanes.max(1) as f64);
            if used > previous_lanes && measured <= previous_rate * (1.0 + gain) {
                self.desired = previous_lanes;
                self.hold = 12;
                return "revert_no_throughput_gain";
            }
        }
        if self.busy.is_some_and(|b| b >= CPU_TARGET) {
            return "hold_cpu_target";
        }
        if used >= self.maximum || used >= safe_budget {
            return "hold_maximum";
        }
        self.baseline = Some((used, measured));
        self.desired = used + 1;
        "probe_one_more_lane"
    }

    pub fn finish(
        &mut self,
        items: u64,
        elapsed: Duration,
        used: usize,
        safe_budget: usize,
        temperature: Option<u32>,
        sampled_at: std::time::Instant,
        pressured: bool,
        before: Option<Counters>,
        after: Option<Counters>,
    ) -> Value {
        let seconds = elapsed.as_secs_f64().max(0.000_001);
        let rate = items as f64 / seconds;
        let delta = before
            .as_ref()
            .zip(after.as_ref())
            .and_then(|(before, after)| {
                if before.len() != after.len() {
                    return None;
                }
                before.iter().try_fold(0u64, |sum, (package, count)| {
                    sum.checked_add(after.get(package)?.checked_sub(*count)?)
                })
            });
        let counter_changed = before.is_some() && after.is_some() && delta.is_none();
        let mut action = "disabled";
        if self.enabled {
            // Several chunks may finish during a single two-second sensor sample.
            // Never compound the temperature cut for that same reading.
            let fresh_hot = temperature.is_some_and(|t| t >= 78_000)
                && self.last_cut_sample != Some(sampled_at);
            if pressured || delta.is_some_and(|d| d > 0) || fresh_hot {
                self.last_cut_sample = Some(sampled_at);
                self.desired = (used / 2).max(1).min(safe_budget.max(1));
                self.hold = 6;
                self.baseline = None;
                self.reset_window();
                action = "backoff_pressure_or_throttle";
            } else if safe_budget < self.desired {
                self.desired = safe_budget.max(1);
                self.hold = 3;
                self.baseline = None;
                self.reset_window();
                action = "backoff_thermal_budget";
            } else if temperature.is_none()
                || counter_changed
                || temperature.is_some_and(|t| t >= 70_000)
            {
                self.hold = self.hold.max(3);
                self.baseline = None;
                self.reset_window();
                action = "hold_telemetry_or_temperature";
            } else if self.hold > 0 {
                self.hold -= 1;
                self.reset_window();
                action = "hold_cooldown";
            } else {
                if self.samples == 0 {
                    self.window_start = cpu_ticks();
                }
                self.window_items = self.window_items.saturating_add(items);
                self.window_seconds += seconds;
                self.samples += 1;
                action = "measure";
                if self.samples >= 3 && self.window_seconds >= 2.0 {
                    let measured = self.window_items as f64 / self.window_seconds;
                    self.busy = self
                        .window_start
                        .zip(cpu_ticks())
                        .and_then(|(a, b)| busy_fraction(a, b));
                    action = self.decide(used, safe_budget, measured);
                    self.reset_window();
                }
            }
        }
        json!({"event":"lease_throughput","autotune_enabled":self.enabled,"rate_per_second":rate,
            "chunk_seconds":seconds,"chunk_items":items,"threads_used":used,"threads_next":self.desired.min(safe_budget).max(1),
            "last_window_cpu_pct":self.busy.map(|b|b*100.),"target_cpu_pct":CPU_TARGET*100.,
            "configured_max":self.maximum,"package_celsius":temperature.map(|t| t as f64/1000.0),
            "package_throttle_delta":delta,"pressure_observed":pressured,"governor_action":action})
    }
}

pub fn publish(directory: &std::path::Path, event: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let payload = serde_json::to_vec(event)?;
    let temporary = directory.join("governor.tmp");
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(err);
    }
    fs::rename(&temporary, directory.join("governor.json"))
}

/// Reads the last atomically published governor event, returning `None` if the
/// file is missing, unreadable, truncated, or corrupted.
#[allow(dead_code)]
pub fn load_published(directory: &std::path::Path) -> Option<Value> {
    let raw = fs::read_to_string(directory.join("governor.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value.is_object().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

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
                "lts-governor-{label}-{}-{nanos}-{seq}",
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

    #[test]
    fn probe_below_target_and_revert_regression_even_at_target() {
        let mut g = Governor::new(24);
        g.busy = busy_fraction((0, 0), (1000, 10));
        assert_eq!(g.decide(20, 24, 100.), "probe_one_more_lane");
        assert_eq!(g.decide(21, 24, 104.), "probe_one_more_lane");
        g.busy = busy_fraction((1000, 10), (2000, 11));
        assert_eq!(g.decide(22, 24, 103.), "revert_no_throughput_gain");
        assert_eq!(g.desired, 21);
        assert_eq!(g.decide(21, 24, 104.), "hold_cpu_target");
        assert_eq!(busy_fraction((1, 1), (1, 1)), None);
        assert_eq!(busy_fraction((100, 10), (101, 12)), None);
    }

    #[test]
    fn cached_heat_cuts_once_but_new_pressure_is_immediate() {
        let mut g = Governor::new(24);
        g.enabled = true;
        g.desired = 12;
        let now = std::time::Instant::now();
        let mut step = |sample, pressure, limit| {
            g.finish(
                100,
                Duration::from_millis(50),
                g.threads(24),
                limit,
                Some(78_000),
                sample,
                pressure,
                None,
                None,
            );
            g.threads(24)
        };
        assert_eq!(step(now, false, 8), 6);
        assert_eq!(step(now, false, 8), 6);
        assert_eq!(step(now, false, 5), 5);
        assert_eq!(step(now, true, 5), 2);
        assert_eq!(step(now + Duration::from_secs(2), false, 5), 1);
    }

    #[test]
    fn publish_recovers_from_leftover_tmp_file() {
        let dir = TempDir::new("leftover-tmp");
        let existing = json!({"event": "lease_throughput", "threads_next": 4});
        publish(&dir.0, &existing).unwrap();

        // Simulate a crash mid-write leaving a truncated/corrupted governor.tmp behind.
        let tmp_path = dir.0.join("governor.tmp");
        fs::write(&tmp_path, b"{\"event\":\"lease_throughput\",\"partial\":").unwrap();
        assert!(tmp_path.exists());

        // Reading persisted state must ignore the leftover .tmp and return the last valid snapshot.
        assert_eq!(load_published(&dir.0), Some(existing));

        // A subsequent publish atomically replaces governor.json and removes governor.tmp.
        let recovered = json!({"event": "lease_throughput", "threads_next": 6, "governor_action": "probe_one_more_lane"});
        publish(&dir.0, &recovered).unwrap();
        assert!(!tmp_path.exists());
        assert_eq!(load_published(&dir.0), Some(recovered));
    }

    #[test]
    fn publish_and_load_recover_from_corrupted_or_truncated_governor_json() {
        let dir = TempDir::new("corrupt-json");
        let json_path = dir.0.join("governor.json");

        assert_eq!(load_published(&dir.0), None);

        for broken in [
            &b""[..],
            &b"{\"event\":\"lease_throughput\",\"threads_ne"[..],
            &b"\xff\xfe\x00not-utf8"[..],
            &b"[1, 2, 3]"[..],
            &b"42"[..],
        ] {
            fs::write(&json_path, broken).unwrap();
            assert_eq!(load_published(&dir.0), None);
        }

        let valid = json!({"event": "lease_throughput", "threads_next": 3, "governor_action": "hold_cooldown"});
        publish(&dir.0, &valid).unwrap();
        assert!(!dir.0.join("governor.tmp").exists());
        assert_eq!(load_published(&dir.0), Some(valid));

        // Publishing to a nonexistent directory returns an error cleanly without panicking.
        let missing = dir.0.join("does-not-exist");
        assert!(publish(&missing, &json!({"event": "lease_throughput"})).is_err());
        assert_eq!(load_published(&missing), None);
    }

    #[test]
    fn rapid_thermal_spike_and_cooldown_hysteresis_recovery() {
        let mut g = Governor::new(16);
        g.enabled = true;
        g.desired = 16;
        let t0 = std::time::Instant::now();

        // 1. Rapid spike to 80C cuts lanes in half and starts a 6-chunk cooldown.
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(80_000),
            t0,
            false,
            None,
            None,
        );
        assert_eq!(ev["governor_action"], "backoff_pressure_or_throttle");
        assert_eq!(ev["threads_next"], 8);
        assert_eq!(g.hold, 6);

        // 2. Another chunk finishing within the same cached 80C sample must not double-cut.
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(80_000),
            t0,
            false,
            None,
            None,
        );
        assert_eq!(ev["governor_action"], "hold_telemetry_or_temperature");
        assert_eq!(ev["threads_next"], 8);
        assert_eq!(g.hold, 6);

        // 3. Second rapid spike on a fresh sensor reading (82C) cuts again to 4 lanes.
        let t1 = t0 + Duration::from_secs(2);
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(82_000),
            t1,
            false,
            None,
            None,
        );
        assert_eq!(ev["governor_action"], "backoff_pressure_or_throttle");
        assert_eq!(ev["threads_next"], 4);
        assert_eq!(g.hold, 6);

        // 4. Cooling into the warm hysteresis band (72C >= 70C) holds without decrementing cooldown.
        let t2 = t1 + Duration::from_secs(2);
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(72_000),
            t2,
            false,
            None,
            None,
        );
        assert_eq!(ev["governor_action"], "hold_telemetry_or_temperature");
        assert_eq!(ev["threads_next"], 4);
        assert_eq!(g.hold, 6);

        // 5. Cool below 70C (64C): 4 chunks drain hold from 6 -> 2.
        let t3 = t2 + Duration::from_secs(2);
        for expected_hold in [5, 4, 3, 2] {
            let ev = g.finish(
                1_000,
                Duration::from_secs(1),
                g.threads(16),
                16,
                Some(64_000),
                t3,
                false,
                None,
                None,
            );
            assert_eq!(ev["governor_action"], "hold_cooldown");
            assert_eq!(ev["threads_next"], 4);
            assert_eq!(g.hold, expected_hold);
        }

        // 6. Brief bounce back into the warm band (71C) raises hold back to the 3-chunk hysteresis floor.
        let t4 = t3 + Duration::from_secs(2);
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(71_000),
            t4,
            false,
            None,
            None,
        );
        assert_eq!(ev["governor_action"], "hold_telemetry_or_temperature");
        assert_eq!(g.hold, 3);

        // 7. Cool below 70C (62C) again: 3 cooldown chunks drain hold to 0.
        let t5 = t4 + Duration::from_secs(2);
        for expected_hold in [2, 1, 0] {
            let ev = g.finish(
                1_000,
                Duration::from_secs(1),
                g.threads(16),
                16,
                Some(62_000),
                t5,
                false,
                None,
                None,
            );
            assert_eq!(ev["governor_action"], "hold_cooldown");
            assert_eq!(g.hold, expected_hold);
        }

        // 8. Three clean chunks spanning >=2s recover by probing one extra lane (4 -> 5).
        for step in 0..2 {
            let ev = g.finish(
                1_000,
                Duration::from_secs(1),
                g.threads(16),
                16,
                Some(62_000),
                t5 + Duration::from_secs(step),
                false,
                None,
                None,
            );
            assert_eq!(ev["governor_action"], "measure");
            assert_eq!(ev["threads_next"], 4);
        }
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(62_000),
            t5 + Duration::from_secs(2),
            false,
            None,
            None,
        );
        assert_eq!(ev["governor_action"], "probe_one_more_lane");
        assert_eq!(ev["threads_next"], 5);
        assert_eq!(g.threads(16), 5);

        // 9. Package throttle counter increment triggers immediate backoff even at cool temp.
        let before = Counters::from([("0".to_string(), 10)]);
        let after = Counters::from([("0".to_string(), 11)]);
        let ev = g.finish(
            1_000,
            Duration::from_secs(1),
            g.threads(16),
            16,
            Some(60_000),
            t5 + Duration::from_secs(4),
            false,
            Some(before),
            Some(after),
        );
        assert_eq!(ev["governor_action"], "backoff_pressure_or_throttle");
        assert_eq!(ev["package_throttle_delta"], 1);
        assert_eq!(ev["threads_next"], 2);
    }
}
