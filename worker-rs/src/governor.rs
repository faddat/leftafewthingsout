//! Opt-in empirical lease concurrency control. Never overrides pressure guards.
//! LTS_AUTOTUNE=1 starts at two lanes (bounded by LTS_THREADS); probes one extra
//! lane after >=3 clean chunks and >=2 seconds. A probe needs >5% rate gain.
use serde_json::{json, Value};
use std::{collections::BTreeMap, env, fs, time::Duration};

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
    enabled: bool,
    maximum: usize,
    desired: usize,
    hold: usize,
    baseline: Option<(usize, f64)>,
    window_items: u64,
    window_seconds: f64,
    samples: usize,
}
impl Governor {
    pub fn new(maximum: usize) -> Self {
        let enabled = env::var("LTS_AUTOTUNE").as_deref() == Ok("1");
        Self {
            enabled,
            maximum,
            desired: if enabled { maximum.min(2) } else { maximum },
            hold: 0,
            baseline: None,
            window_items: 0,
            window_seconds: 0.0,
            samples: 0,
        }
    }
    pub fn threads(&self, safe_budget: usize) -> usize {
        self.desired.min(safe_budget).max(1)
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    fn reset_window(&mut self) {
        self.window_items = 0;
        self.window_seconds = 0.0;
        self.samples = 0;
    }
    pub fn finish(
        &mut self,
        items: u64,
        elapsed: Duration,
        used: usize,
        safe_budget: usize,
        temperature: Option<u32>,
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
            if pressured || delta.is_some_and(|d| d > 0) || temperature.is_some_and(|t| t >= 78_000)
            {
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
                self.window_items += items;
                self.window_seconds += seconds;
                self.samples += 1;
                action = "measure";
                if self.samples >= 3 && self.window_seconds >= 2.0 {
                    let measured = self.window_items as f64 / self.window_seconds;
                    if let Some((previous_lanes, previous_rate)) = self.baseline.take() {
                        if used > previous_lanes && measured <= previous_rate * 1.05 {
                            self.desired = previous_lanes;
                            self.hold = 12;
                            action = "revert_no_throughput_gain";
                        } else if used < self.maximum && used < safe_budget {
                            self.baseline = Some((used, measured));
                            self.desired = used + 1;
                            action = "probe_one_more_lane";
                        } else {
                            action = "hold_maximum";
                        }
                    } else if used < self.maximum && used < safe_budget {
                        self.baseline = Some((used, measured));
                        self.desired = used + 1;
                        action = "probe_one_more_lane";
                    } else {
                        action = "hold_maximum";
                    }
                    self.reset_window();
                }
            }
        }
        json!({"event":"lease_throughput","autotune_enabled":self.enabled,"rate_per_second":rate,
            "chunk_seconds":seconds,"chunk_items":items,"threads_used":used,"threads_next":self.desired.min(safe_budget).max(1),
            "configured_max":self.maximum,"package_celsius":temperature.map(|t| t as f64/1000.0),
            "package_throttle_delta":delta,"pressure_observed":pressured,"governor_action":action})
    }
}

pub fn publish(directory: &std::path::Path, event: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let temporary = directory.join("governor.tmp");
    let mut file = fs::File::create(&temporary)?;
    file.write_all(&serde_json::to_vec(event)?)?;
    file.sync_all()?;
    fs::rename(temporary, directory.join("governor.json"))
}
