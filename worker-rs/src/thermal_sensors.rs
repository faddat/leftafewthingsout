//! Cross-OS CPU/package thermal telemetry, hard-cap hysteresis, and alerting.
//!
//! - Linux: `/sys/class/thermal/thermal_zone*` and `/sys/class/hwmon/*` sensors.
//! - macOS: native Darwin thermal pressure level (`com.apple.system.thermalpressurelevel`
//!   via `macos::thermal_pressure_level()`, with Intel `xcpm` fallback).
//! - Windows: graceful fallback when unprivileged ACPI thermal sensors are unavailable.
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Raw platform sensor reading before hysteresis or shared-latch coordination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThermalReading {
    /// Temperature in millidegrees Celsius (exact on Linux sysfs, or pressure-equivalent
    /// millidegrees on macOS so `LTS_HARD_TEMP_C` and hysteresis apply uniformly).
    pub temp_mc: Option<u32>,
    /// Telemetry source identifier for logs and alerts.
    pub source: &'static str,
    /// Discrete OS thermal pressure tier when available (macOS `OSThermalPressureLevel` 0..=4).
    pub pressure_level: Option<u32>,
}

/// Cached thermal evaluation shared across worker threads.
#[derive(Debug, Clone, Copy)]
pub struct ThermalSample {
    pub temp_mc: Option<u32>,
    pub hot: bool,
    pub hard_breach: bool,
    pub sampled_at: Instant,
    pub source: &'static str,
    pub pressure_level: Option<u32>,
}

/// User-configured hard temperature cap in millidegrees Celsius (`LTS_HARD_TEMP_C`, clamped 65..=95°C).
pub fn hard_temp_cap_mc() -> u32 {
    env::var("LTS_HARD_TEMP_C")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(85)
        .clamp(65, 95)
        * 1000
}

/// Evaluate soft/hard pause and 10°C cooldown hysteresis for a sensor reading.
/// Returns `(hot, hard_breach)`.
pub fn evaluate_thermal_cap(temp: Option<u32>, was_hot: bool, hard_cap_mc: u32) -> (bool, bool) {
    let soft_hot_mc = 82_000u32.min(hard_cap_mc);
    let resume_mc = soft_hot_mc.saturating_sub(10_000);
    let hard_breach = temp.is_some_and(|t| t >= hard_cap_mc);
    let hot =
        hard_breach || temp.is_some_and(|t| t >= if was_hot { resume_mc } else { soft_hot_mc });
    (hot, hard_breach)
}

/// Map macOS `OSThermalPressureLevel` (`NSProcessInfo.thermalState` tiers) to
/// equivalent millidegrees Celsius for uniform `LTS_HARD_TEMP_C` and hysteresis enforcement:
/// - `0` (Nominal)          -> 50°C (strictly below minimum 55°C resume threshold)
/// - `1` (Moderate / Fair)  -> 74°C (linearly throttles thread budget; holds cooldown hysteresis)
/// - `2` (Heavy / Serious)  -> 82°C (triggers soft thermal pause; hard breach if cap <= 82°C)
/// - `3+` (Trapping / Crit) -> 95°C (always breaches any clamped `LTS_HARD_TEMP_C` and alerts)
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn macos_pressure_to_mc(level: u32) -> u32 {
    match level {
        0 => 50_000,
        1 => 74_000,
        2 => 82_000,
        _ => 95_000,
    }
}

/// Convert Windows ACPI `MSAcpi_ThermalZoneTemperature` (tenths of Kelvin) into
/// millidegrees Celsius, rejecting values outside `(0°C, 150°C)`.
#[allow(dead_code)]
pub fn kelvin_tenths_to_mc(raw_tenths_k: u32) -> Option<u32> {
    if raw_tenths_k <= 2732 || raw_tenths_k >= 4232 {
        return None;
    }
    Some((raw_tenths_k - 2732) * 100)
}

/// Linearly scale the active thread budget from `configured` at `soft_hot - 12°C`
/// down to `1` at `soft_hot`. Missing readings leave `configured` unchanged.
pub fn thread_budget_for_temp(configured: usize, temp_mc: Option<u32>, hard_cap_mc: u32) -> usize {
    let soft_hot_mc = 82_000u32.min(hard_cap_mc);
    let ramp_start_mc = soft_hot_mc.saturating_sub(12_000);
    match temp_mc {
        Some(t) if t >= ramp_start_mc => (configured
            .saturating_mul(soft_hot_mc.saturating_sub(t) as usize)
            / 12_000)
            .clamp(1, configured),
        _ => configured,
    }
}

/// Scan Linux thermal zones and hwmon CPU/package temperature inputs under the given roots.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn read_linux_thermal_from(thermal_root: &Path, hwmon_root: &Path) -> Option<u32> {
    let mut temps = Vec::new();
    let mut read_temp = |path: PathBuf| {
        if let Some(t) = fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|t| *t > 0 && *t < 150_000)
        {
            temps.push(t);
        }
    };
    if let Ok(zones) = fs::read_dir(thermal_root) {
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
    if let Ok(devices) = fs::read_dir(hwmon_root) {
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
    temps.into_iter().max()
}

/// Read the current platform's thermal sensor once (uncached).
pub fn read_platform_thermal() -> ThermalReading {
    #[cfg(target_os = "linux")]
    {
        ThermalReading {
            temp_mc: read_linux_thermal_from(
                Path::new("/sys/class/thermal"),
                Path::new("/sys/class/hwmon"),
            ),
            source: "linux_sysfs",
            pressure_level: None,
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(level) = crate::macos::thermal_pressure_level() {
            ThermalReading {
                temp_mc: Some(macos_pressure_to_mc(level)),
                source: "macos_thermal_pressure",
                pressure_level: Some(level),
            }
        } else {
            ThermalReading {
                temp_mc: None,
                source: "macos_thermal_unavailable",
                pressure_level: None,
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| {
            eprintln!(
                "Windows thermal sensor telemetry unavailable without elevated ACPI access; \
                 continuing with graceful fallback"
            );
        });
        ThermalReading {
            temp_mc: None,
            source: "windows_graceful_fallback",
            pressure_level: None,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        ThermalReading {
            temp_mc: None,
            source: "unsupported_os",
            pressure_level: None,
        }
    }
}

/// Emit a rate-limited (30s) structured JSON thermal alert to stderr and optional state dir.
pub fn emit_thermal_alert(temp_mc: u32, hard_cap_mc: u32, source: &str) {
    static LAST_ALERT: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    let mut last = LAST_ALERT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|w| w.elapsed() < Duration::from_secs(30)) {
        return;
    }
    *last = Some(Instant::now());
    let alert = json!({
        "event": "thermal_alert",
        "source": source,
        "package_celsius": temp_mc as f64 / 1000.0,
        "hard_cap_celsius": hard_cap_mc as f64 / 1000.0,
        "resume_celsius": 82_000u32.min(hard_cap_mc).saturating_sub(10_000) as f64 / 1000.0,
        "action": "hard_pause_until_cool",
    });
    eprintln!("{alert}");
    if let Some(dir) = env::var_os("LTS_STATE") {
        let p = PathBuf::from(dir).join("thermal_alert.json");
        let _ = fs::write(&p, serde_json::to_vec_pretty(&alert).unwrap_or_default());
    }
}

/// Sample CPU/package thermal state at most once per two seconds across all threads.
pub fn sample() -> ThermalSample {
    static CACHE: OnceLock<Mutex<Option<ThermalSample>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = *cache {
        if cached.sampled_at.elapsed() < Duration::from_secs(2) {
            return cached;
        }
    }
    let was_hot = cache.as_ref().is_some_and(|c| c.hot);
    let reading = read_platform_thermal();
    let hard_cap = hard_temp_cap_mc();
    let (hot_local, hard_breach) = evaluate_thermal_cap(reading.temp_mc, was_hot, hard_cap);
    if hard_breach {
        if let Some(t) = reading.temp_mc {
            emit_thermal_alert(t, hard_cap, reading.source);
        }
    }
    #[cfg(unix)]
    let hot = hard_breach || crate::thermal_shared::cooldown(reading.temp_mc, was_hot, hot_local);
    #[cfg(not(unix))]
    let hot = hot_local;
    let fresh = ThermalSample {
        temp_mc: reading.temp_mc,
        hot,
        hard_breach,
        sampled_at: Instant::now(),
        source: reading.source,
        pressure_level: reading.pressure_level,
    };
    *cache = Some(fresh);
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_pressure_tiers_enforce_cross_os_hysteresis() {
        let default_cap = 85_000;
        // Nominal (0 -> 50°C): cool.
        let nominal = Some(macos_pressure_to_mc(0));
        assert_eq!(evaluate_thermal_cap(nominal, false, default_cap), (false, false));

        // Moderate (1 -> 74°C): warm (throttles budget), does not pause from cool state.
        let moderate = Some(macos_pressure_to_mc(1));
        assert_eq!(evaluate_thermal_cap(moderate, false, default_cap), (false, false));
        assert!(thread_budget_for_temp(12, moderate, default_cap) < 12);

        // Heavy (2 -> 82°C): triggers soft pause at default 85°C cap.
        let heavy = Some(macos_pressure_to_mc(2));
        assert_eq!(evaluate_thermal_cap(heavy, false, default_cap), (true, false));

        // Hysteresis: dropping from Heavy to Moderate (74°C >= 72°C resume) stays paused.
        assert_eq!(evaluate_thermal_cap(moderate, true, default_cap), (true, false));

        // Returning to Nominal (50°C < 72°C resume) clears the thermal latch.
        assert_eq!(evaluate_thermal_cap(nominal, true, default_cap), (false, false));

        // Trapping/Critical (3 -> 95°C) always triggers hard breach even at max 95°C cap.
        let critical = Some(macos_pressure_to_mc(3));
        assert_eq!(evaluate_thermal_cap(critical, false, 95_000), (true, true));
        assert_eq!(evaluate_thermal_cap(Some(macos_pressure_to_mc(4)), false, 95_000), (true, true));

        // Tight custom LTS_HARD_TEMP_C=74°C: Moderate (74°C) hard-breaches immediately,
        // and Nominal (50°C < 64°C resume) resumes cleanly.
        assert_eq!(evaluate_thermal_cap(moderate, false, 74_000), (true, true));
        assert_eq!(evaluate_thermal_cap(nominal, true, 74_000), (false, false));
        // Even at minimum clamped cap (65°C, resume 55°C), Nominal (50°C) resumes cleanly.
        assert_eq!(evaluate_thermal_cap(nominal, true, 65_000), (false, false));
    }

    #[test]
    fn windows_graceful_fallback_and_kelvin_conversion() {
        // Missing sensor (graceful Windows fallback) never false-triggers pause or alert.
        assert_eq!(evaluate_thermal_cap(None, false, 85_000), (false, false));
        assert_eq!(evaluate_thermal_cap(None, true, 85_000), (false, false));
        assert_eq!(thread_budget_for_temp(8, None, 85_000), 8);

        // ACPI tenths of Kelvin conversion (e.g., 3482 -> 75.0°C = 75_000 mC).
        assert_eq!(kelvin_tenths_to_mc(3482), Some(75_000));
        assert_eq!(kelvin_tenths_to_mc(3582), Some(85_000));
        assert_eq!(kelvin_tenths_to_mc(0), None);
        assert_eq!(kelvin_tenths_to_mc(2732), None);
        assert_eq!(kelvin_tenths_to_mc(4232), None);

        // Converted Windows reading participates in hysteresis identically.
        let hot = kelvin_tenths_to_mc(3582);
        let mid = kelvin_tenths_to_mc(3502); // 77°C
        let cool = kelvin_tenths_to_mc(3402); // 67°C
        assert_eq!(evaluate_thermal_cap(hot, false, 85_000), (true, true));
        assert_eq!(evaluate_thermal_cap(mid, true, 85_000), (true, false));
        assert_eq!(evaluate_thermal_cap(cool, true, 85_000), (false, false));
    }

    #[test]
    fn linux_sysfs_fixture_picks_max_valid_cpu_sensor() {
        let root = std::env::temp_dir().join(format!(
            "lts-thermal-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let thermal = root.join("thermal");
        let hwmon = root.join("hwmon");
        fs::create_dir_all(thermal.join("thermal_zone0")).unwrap();
        fs::create_dir_all(thermal.join("thermal_zone1")).unwrap();
        fs::create_dir_all(hwmon.join("hwmon0")).unwrap();
        fs::create_dir_all(hwmon.join("hwmon1")).unwrap();

        fs::write(thermal.join("thermal_zone0/type"), "x86_pkg_temp\n").unwrap();
        fs::write(thermal.join("thermal_zone0/temp"), "73500\n").unwrap();
        // Non-CPU zone ignored even if hotter.
        fs::write(thermal.join("thermal_zone1/type"), "iwlwifi_1\n").unwrap();
        fs::write(thermal.join("thermal_zone1/temp"), "91000\n").unwrap();
        // coretemp hwmon sensor is hottest valid CPU reading.
        fs::write(hwmon.join("hwmon0/name"), "coretemp\n").unwrap();
        fs::write(hwmon.join("hwmon0/temp1_input"), "78250\n").unwrap();
        // Bogus out-of-range reading ignored.
        fs::write(hwmon.join("hwmon0/temp2_input"), "250000\n").unwrap();
        // Non-CPU hwmon ignored.
        fs::write(hwmon.join("hwmon1/name"), "nvme\n").unwrap();
        fs::write(hwmon.join("hwmon1/temp1_input"), "89000\n").unwrap();

        let reading = read_linux_thermal_from(&thermal, &hwmon);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(reading, Some(78_250));
    }
}
