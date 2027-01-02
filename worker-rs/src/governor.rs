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
            let gain = 0.05_f64.min(0.5 / previous_lanes as f64);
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
                self.window_items += items;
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
    let temporary = directory.join("governor.tmp");
    let mut file = fs::File::create(&temporary)?;
    file.write_all(&serde_json::to_vec(event)?)?;
    file.sync_all()?;
    fs::rename(temporary, directory.join("governor.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
