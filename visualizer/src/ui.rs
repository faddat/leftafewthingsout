//! Dashboard markup and SVG are rendered in Rust; the browser needs no scripts.
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn txt(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
fn n(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}
fn gpu_reading(v: &Value) -> String {
    if !v["gpu_pct"].is_number() {
        return "Unavailable".into();
    }
    if v["gpu_source"] == "proc_fdinfo_drm_engine_delta" {
        format!("{} · accessible-client estimate", pct(&v["gpu_pct"]))
    } else {
        pct(&v["gpu_pct"])
    }
}
fn count(v: &Value) -> String {
    if v.is_null() {
        return "—".into();
    }
    let s = txt(v);
    let (whole, tail) = s.split_once('.').unwrap_or((&s, ""));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',')
        }
        out.push(c)
    }
    if !tail.is_empty() {
        out.push('.');
        out.push_str(tail)
    }
    out
}
fn age(v: &Value) -> String {
    if v.is_null() || n(v) <= 0.0 {
        return "unknown".into();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let m = ((now - n(v)) / 60.0).max(0.0) as u64;
    match m {
        0 => "just now".into(),
        1..=59 => format!("{m}m ago"),
        60..=1439 => format!("{}h ago", m / 60),
        _ => format!("{}d ago", m / 1440),
    }
}
fn stamp(feed: &Value, ts: &Value) -> String {
    if ts.is_null() {
        return "Unavailable".into();
    }
    format!(
        "{}{}",
        if feed["stale"].as_bool().unwrap_or(false)
            || SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64()
                - n(ts)
                > 600.0
        {
            "Stale · "
        } else {
            ""
        },
        age(ts)
    )
}
fn pct(v: &Value) -> String {
    if v.is_null() {
        "—".into()
    } else {
        format!("{}%", txt(v))
    }
}
fn compact(v: &Value) -> String {
    let x = n(v);
    if v.is_null() {
        "—".into()
    } else if x >= 1e9 {
        format!("{:.2}B", x / 1e9)
    } else if x >= 1e6 {
        format!("{:.1}M", x / 1e6)
    } else {
        count(v)
    }
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn url(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn put(m: &mut BTreeMap<String, String>, key: &str, value: impl AsRef<str>) {
    m.insert(key.into(), esc(value.as_ref()));
}
fn raw(m: &mut BTreeMap<String, String>, key: &str, value: String) {
    m.insert(key.into(), value);
}
fn bar(m: &mut BTreeMap<String, String>, key: &str, value: f64) {
    m.insert(
        key.into(),
        format!(
            "{:.2}",
            if value.is_finite() {
                value.clamp(0.0, 100.0)
            } else {
                0.0
            }
        ),
    );
}
fn safe_color(v: &Value) -> &str {
    let s = v.as_str().unwrap_or("");
    if s.starts_with('#')
        && (s.len() == 7 || s.len() == 4)
        && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        s
    } else {
        "#38bdf8"
    }
}

pub fn render(d: &Value, period: &str) -> String {
    render_with_refresh(d, period, true)
}

/// Live mode can be paused because document reloads reset keyboard focus and scroll.
pub fn render_with_refresh(d: &Value, period: &str, live: bool) -> String {
    let period = if period == "week" { "week" } else { "all" };
    let mut m = BTreeMap::new();
    raw(
        &mut m,
        "refreshMeta",
        if live {
            "<meta http-equiv=\"refresh\" content=\"30\" />".into()
        } else {
            String::new()
        },
    );
    put(
        &mut m,
        "allUrl",
        format!("?period=all&live={}", u8::from(live)),
    );
    put(
        &mut m,
        "weekUrl",
        format!("?period=week&live={}", u8::from(live)),
    );
    put(
        &mut m,
        "refreshUrl",
        format!("?period={period}&live={}", u8::from(live)),
    );
    put(
        &mut m,
        "toggleUrl",
        format!("?period={period}&live={}", u8::from(!live)),
    );
    put(
        &mut m,
        "toggleLabel",
        if live {
            "Pause refresh"
        } else {
            "Auto-refresh: 30s"
        },
    );
    let l = &d["linux214"];
    let mac = &d["macbook"];
    let p = &d["public_protocol"];
    put(
        &mut m,
        "allPressed",
        if period == "all" { "true" } else { "false" },
    );
    put(
        &mut m,
        "weekPressed",
        if period == "week" { "true" } else { "false" },
    );
    put(
        &mut m,
        "subStatus",
        format!("Iroh swarm · signer M2 Max · updated {}", age(&d["ts"])),
    );
    for (key, value) in [
        ("kpiPts", &d["v2_summary"]["liquid_pts"]),
        ("kpiRoots", &d["v2_summary"]["roots"]),
        ("kpiReceipts", &d["total_receipts"]),
        ("kpiPublic", &p["public_nodes_online"]),
    ] {
        put(&mut m, key, count(value));
    }
    put(
        &mut m,
        "kpiFps",
        if live { "30s refresh" } else { "Paused" },
    );
    put(&mut m, "cascadeBadge", "Local log");
    let board = &d["feeds"]["board"];
    let site = &d["feeds"]["site"];
    let rank = &board["value"][period];
    let s = &site["value"];
    put(&mut m, "boardAge", stamp(board, &board["fetched"]));
    let counted = if s["counted"].is_number() {
        Value::from(n(&s["counted"]) / 1000.0)
    } else {
        site["fetched"].clone()
    };
    put(&mut m, "siteAge", stamp(site, &counted));
    put(
        &mut m,
        "rank",
        if rank.is_null() {
            "—".into()
        } else {
            format!("#{}", txt(&rank["rank"]))
        },
    );
    put(&mut m, "points", count(&rank["points"]));
    put(
        &mut m,
        "results",
        if rank.is_null() {
            String::new()
        } else {
            format!(
                "{} {}",
                count(&rank["results"]),
                if period == "all" {
                    "Lean proofs"
                } else {
                    "accepted results"
                }
            )
        },
    );
    let ahead = &rank["ahead"];
    put(
        &mut m,
        "gap",
        if rank.is_null() {
            "Outside published standings / unavailable".into()
        } else if ahead.is_null() {
            "Leading the board".into()
        } else {
            format!(
                "{} pts behind {}",
                count(&Value::from(n(&ahead["points"]) - n(&rank["points"]))),
                txt(&ahead["handle"])
            )
        },
    );
    bar(
        &mut m,
        "chase",
        100.0 * n(&rank["points"])
            / n(if ahead.is_null() {
                &rank["points"]
            } else {
                &ahead["points"]
            })
            .max(1.0),
    );
    for key in ["solved", "claims", "open"] {
        put(&mut m, key, count(&s[key]));
    }
    put(
        &mut m,
        "agents",
        if s.is_null() {
            "Site activity unavailable".into()
        } else {
            format!(
                "{} live agents across {} problems",
                count(&s["agents"]),
                count(&s["problems"])
            )
        },
    );
    let a = &d["activity"];
    let bins = rows(&a["bins"]);
    let total: f64 = bins.iter().map(n).sum();
    let diff = total - n(&a["previous"]);
    put(
        &mut m,
        "volume",
        if a.is_null() {
            "—".into()
        } else {
            count(&Value::from(total as u64))
        },
    );
    put(
        &mut m,
        "delta",
        if a.is_null() {
            String::new()
        } else {
            format!("{diff:+.0} vs prior 24h")
        },
    );
    put(
        &mut m,
        "repeats",
        if a.is_null() {
            String::new()
        } else {
            format!("{} repeats excluded", count(&a["repeats"]))
        },
    );
    let receipts = rows(&d["recent_receipts"]);
    put(
        &mut m,
        "lastReceipt",
        receipts
            .first()
            .map(|r| format!("Latest {}", age(&r["ts"])))
            .unwrap_or_else(|| "No receipts yet".into()),
    );
    let max = bins.iter().map(n).fold(1.0, f64::max);
    let mut hours = String::new();
    for (i, b) in bins.iter().enumerate() {
        let _ = write!(
            hours,
            "<i style=\"height:{}%;opacity:{}\" title=\"{}–{} hours ago · {} new receipts\"></i>",
            if n(b) > 0.0 {
                (100.0 * n(b) / max).max(10.0)
            } else {
                6.0
            },
            if n(b) > 0.0 { 1.0 } else { 0.32 },
            bins.len() - i,
            bins.len() - i - 1,
            n(b)
        );
    }
    raw(&mut m, "hours", hours);
    put(&mut m, "load214", format!("Load {}", txt(&l["loadavg"][0])));
    put(
        &mut m,
        "cpu214Pct",
        format!("{} / {}", txt(&l["loadavg"][0]), txt(&l["cpu_cores"])),
    );
    bar(&mut m, "cpu214Bar", n(&l["load_per_core_pct"]));
    put(
        &mut m,
        "ram214Text",
        format!(
            "{} / {}G ({}G free)",
            txt(&l["ram_used_gib"]),
            txt(&l["ram_total_gib"]),
            txt(&l["ram_available_gib"])
        ),
    );
    bar(&mut m, "ram214Bar", n(&l["ram_used_pct"]));
    put(
        &mut m,
        "loadMac",
        format!("Load {}", txt(&mac["loadavg"][0])),
    );
    put(&mut m, "cpuMacPct", pct(&mac["cpu_busy_pct"]));
    bar(&mut m, "cpuMacBar", n(&mac["cpu_busy_pct"]));
    put(
        &mut m,
        "macRam",
        format!(
            "{} of {} GiB",
            pct(&mac["ram_used_pct"]),
            txt(&mac["ram_total_gib"])
        ),
    );
    bar(&mut m, "macRamBar", n(&mac["ram_used_pct"]));
    for (v, suffix) in [(l, "214"), (mac, "Mac")] {
        put(
            &mut m,
            &format!("gpu{suffix}Pct"),
            if !v["gpu_pct"].is_null() {
                gpu_reading(v)
            } else if v["gpu_active"].as_bool().unwrap_or(false) {
                "Utilization unavailable".into()
            } else {
                "—".into()
            },
        );
        bar(&mut m, &format!("gpu{suffix}Bar"), n(&v["gpu_pct"]));
        put(
            &mut m,
            &format!("mitm{suffix}Text"),
            format!("f={}/40k", count(&v["mitm_f"])),
        );
        bar(&mut m, &format!("mitm{suffix}Bar"), n(&v["mitm_f"]) / 400.0);
    }
    put(
        &mut m,
        "nvmeMacText",
        format!("{}/274.8B", compact(&mac["nvme_cur"])),
    );
    bar(
        &mut m,
        "nvmeMacBar",
        100.0 * n(&mac["nvme_cur"]) / n(&mac["nvme_max"]).max(1.0),
    );
    let max = rows(&d["pareto"])
        .iter()
        .map(|v| n(&v["pts_per_1m_nc"]))
        .fold(500.0, f64::max);
    let mut out = String::new();
    for r in rows(&d["pareto"]) {
        let _=write!(out,"<div class=\"meter-row\"><div class=\"meter-head\"><span>{} ({}r/{}p)</span><span>{:.1}/1M</span></div><div class=\"meter-track\"><div class=\"meter-fill\" style=\"width:{}%;background:{}\"></div></div></div>",esc(&txt(&r["arm"])),esc(&count(&r["roots"])),esc(&count(&r["pts"])),n(&r["pts_per_1m_nc"]),(100.0*n(&r["pts_per_1m_nc"])/max).clamp(0.0,100.0),safe_color(&r["color"]));
    }
    raw(&mut m, "paretoList", out);
    let workers = rows(&d["workers"]);
    let active = workers.iter().filter(|v| v["status"] == "working").count();
    put(
        &mut m,
        "activeCnt",
        format!("{active}/{} recent logs", workers.len()),
    );
    let mut out = String::new();
    for w in workers {
        let _=write!(out,"<div class=\"worker-item {}\"><div><div class=\"prob-tag\">{}</div><div class=\"arm-tag\">{} · {}</div></div><span>{}</span></div>",if w["status"]=="working"{"working"}else{"idle"},esc(&txt(&w["problem"])),esc(&txt(&w["model"])),esc(&txt(&w["id"])),esc(if w["status"]=="working" {"Recent log"} else if w["status"]=="idle" {"No recent log"} else {"Unknown"}));
    }
    raw(&mut m, "workersList", out);
    raw(&mut m,"zeroTokenStats",format!("<div><b>Metal search:</b> {}</div><div><b>UHD 770 GPU:</b> {}</div><div><b>NVMe:</b> Linux {} · Mac {}</div><div><b>Iroh leases:</b> {} · <b>Hits:</b> {}</div>",if mac["gpu_active"].as_bool().unwrap_or(false){"recent checkpoint / log"}else{"no recent checkpoint / log"},if l["gpu_active"].as_bool().unwrap_or(false){"recent checkpoint / log"}else{"no recent checkpoint / log"},esc(&compact(&l["nvme_cur"])),esc(&compact(&mac["nvme_cur"])),esc(&count(&d["leases_issued"])),esc(&count(&d["hits_count"]))));
    let mut out = String::new();
    for r in receipts {
        let id = txt(&r["id"]);
        let _=write!(out,"<a class=\"receipt-row\" href=\"https://lefttosolve.com/p/{}\" target=\"_blank\" rel=\"noopener\"><span class=\"pid\">{}</span><time>{}</time><span class=\"seq\">#{}</span></a>",url(&id),esc(&id),age(&r["ts"]),esc(&txt(&r["seq"])));
    }
    raw(&mut m, "receiptList", out);
    let fleet = &d["fleet"];
    let online = d["iroh_ok"].as_bool().unwrap_or(false);
    let total = fleet["online"].as_u64().unwrap_or_default();
    let summary = match fleet["expected"].as_u64() {
        Some(expected) => format!("{total} of {expected} machines online"),
        None => format!("{total} machines online"),
    };
    put(
        &mut m,
        "stageNetTitle",
        format!(
            "IROH MESH · HUB {} · {summary}",
            if online { "REACHABLE" } else { "UNAVAILABLE" }
        ),
    );
    put(
        &mut m,
        "stageRtt",
        if n(&d["iroh_rtt_ms"]) > 0.0 {
            format!("IROH RTT: {} ms", txt(&d["iroh_rtt_ms"]))
        } else {
            "RTT unavailable".into()
        },
    );
    put(&mut m, "peerCountBadge", summary);
    put(
        &mut m,
        "irohBadge",
        if online {
            format!("IROH v{} LIVE", txt(&d["iroh_version"]))
        } else {
            "RECONNECTING".into()
        },
    );
    let mut out = String::new();
    if let Some(machines) = fleet["machines"].as_object() {
        for (name, machine) in machines {
            let (color, status) = if machine["online"] == true {
                ("#34d399", "online")
            } else {
                ("#94a3b8", "stale")
            };
            let _ = write!(
                out,
                "<div><b style=\"color:{color}\">●</b> {} · {} · {status} · CPU {} · GPU {} · RAM {}</div>",
                esc(name), esc(&txt(&machine["role"])),pct(&machine["cpu_pct"]),gpu_reading(machine),pct(&machine["ram_used_pct"])
            );
        }
    }
    if let Some(missing) = fleet["missing"].as_u64().filter(|n| *n > 0) {
        let _ = write!(
            out,
            "<div style=\"color:#fbbf24\">Missing from live telemetry: {missing}</div>"
        );
    }
    for p in rows(&p["public_nodes"]) {
        let _ = write!(
            out,
            "<div><b style=\"color:#f59e0b\">●</b> {} ↔ public relay</div>",
            esc(&txt(p.get("handle").unwrap_or(&p["node_id"])))
        );
    }
    if out.is_empty() {
        out = "No connected peers reported".into()
    }
    raw(&mut m, "connList", out);
    put(
        &mut m,
        "pubOnlineBadge",
        format!(
            "{} online / {} registered",
            count(&p["public_nodes_online"]),
            count(&p["public_nodes_registered"])
        ),
    );
    put(
        &mut m,
        "pubQueue",
        format!("{} curated roots", count(&p["public_queue_depth"])),
    );
    let e = &p["protocol_economics"];
    put(
        &mut m,
        "pubFee",
        format!(
            "{}% Genesis → {}% steady",
            n(&e["current_fee_bps"]) / 100.0,
            e["planned_steady_fee_bps"].as_f64().unwrap_or(500.0) / 100.0
        ),
    );
    put(
        &mut m,
        "pubLedger",
        format!("{} blocks", count(&p["ledger_length"])),
    );
    put(
        &mut m,
        "pubHead",
        txt(&p["ledger_head_sha256"])
            .chars()
            .take(12)
            .collect::<String>(),
    );
    put(
        &mut m,
        "pubPending",
        count(&p["public_pending_verifications"]),
    );
    let mut out = String::new();
    for r in rows(&p["leaderboard"]).iter().take(5) {
        let _=write!(out,"<div class=\"pub-lb-row\"><span class=\"handle\">{}</span><span class=\"credit\">{:.1} pts · {}✓</span></div>",esc(&txt(&r["handle"])),n(&r["net_contributor_credit"]),esc(&count(&r["verified_proofs"])));
    }
    if out.is_empty() {
        out = "<div class=\"pub-empty\">No verified public settlements yet</div>".into()
    }
    raw(&mut m, "pubLeaderboard", out);
    put(&mut m, "cpu214Busy", pct(&l["cpu_busy_pct"]));
    put(
        &mut m,
        "gpu214Scope",
        format!(
            "GPU · {}",
            l["gpu_scope"].as_str().unwrap_or("scope unavailable")
        ),
    );
    bar(&mut m, "cpu214BusyBar", n(&l["cpu_busy_pct"]));
    put(
        &mut m,
        "macThermal",
        if mac["thermal_pressure"].is_null() {
            "Unavailable".into()
        } else {
            txt(&mac["thermal_pressure"])
        },
    );
    let mut linux_workers = String::new();
    if let Some(t) = l["package_celsius"].as_f64() {
        let _ = write!(
            linux_workers,
            "<div class=worker-note>CPU package {t:.0}°C · thermal backoff starts at 70°C</div>"
        );
    }
    for (key, label) in [("ram", "Sextic"), ("mixed", "Mixed triples")] {
        let ram = &l["rust_workers"][key];
        if let (Some(epoch), Some(f)) = (ram["epoch"].as_u64(), ram["f"].as_u64()) {
            let age = &l["rust_worker_status"][key]["age_seconds"];
            let _ = write!(
                linux_workers,
                "<div class=worker-note>{label} · epoch {epoch} · f={f} · {}s ago</div>",
                count(age)
            );
        }
    }
    for key in ["cpu", "gpu"] {
        linux_workers.push_str(&worker_progress(
            key,
            &l["rust_workers"][key],
            &l["rust_worker_status"][key],
        ));
    }
    raw(&mut m, "linuxWorkers", linux_workers);
    let gp = &l["gpu_process"];
    put(
        &mut m,
        "linuxGpuProcess",
        if gp["percent"].is_number() {
            format!("Rust GPU process engine-time share: {}% across {} process(es), sampled {}s. Job attribution, not whole-device busy; may exceed 100% across engines.",txt(&gp["percent"]),count(&gp["process_count"]),txt(&gp["sample_seconds"]))
        } else {
            "Rust GPU process engine-time share unavailable".into()
        },
    );
    let worker = &d["mac_worker"];
    let mut worker_html = String::new();
    for key in ["cpu", "gpu"] {
        let engine = &worker[key];
        let checkpoint = &engine["progress"];
        let label = key.to_uppercase();
        if checkpoint.is_null() {
            let _ = write!(
                worker_html,
                "<div class=\"worker-progress\"><b>{label}</b> · checkpoint unavailable</div>"
            );
            continue;
        }
        let fresh = if engine["active"].as_bool() == Some(true) {
            "recent checkpoint"
        } else {
            "checkpoint not recent"
        };
        let _ = write!(
            worker_html,
            "<div class=\"worker-progress\"><b>Rust {label}</b> · {}<br>",
            fresh
        );
        if !checkpoint["lease"].is_null() {
            let lease = &checkpoint["lease"];
            worker_html.push_str(&screen_depth_note(key, &lease["task"]));
            let lo = n(&lease["start"]);
            let hi = n(&lease["end"]);
            let next = n(&checkpoint["next"]);
            let progress = if hi > lo {
                ((next - lo) / (hi - lo) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            let missing = !(lease["start"].is_number()
                && lease["end"].is_number()
                && checkpoint["next"].is_number()
                && hi > lo);
            let progress_text = if missing {
                "completion unavailable".into()
            } else {
                format!("{progress:.1}% complete")
            };
            let _=write!(worker_html,"{} · cursor {} / {} · {progress_text}<div class=\"meter-track\"><div class=\"meter-fill\" data-missing=\"{missing}\" style=\"width:{progress:.2}%;background:var(--cyan)\"></div></div>",esc(&txt(&lease["task"])),esc(&count(&checkpoint["next"])),esc(&count(&lease["end"])));
        } else if !checkpoint["max_f"].is_null() && n(&checkpoint["max_f"]) > 0.0 {
            let _ = write!(
                worker_html,
                "Sextic epoch {} · f={} / {}",
                esc(&count(&checkpoint["epoch"])),
                esc(&count(&checkpoint["f"])),
                esc(&count(&checkpoint["max_f"]))
            );
        } else {
            let _ = write!(
                worker_html,
                "Lease cursor {} · between leases",
                esc(&count(&checkpoint["next"]))
            );
        }
        let _=write!(worker_html,"<div class=\"worker-note\">Saved {} · checkpoint freshness does not measure CPU/GPU use</div></div>",age(&engine["updated"]));
    }
    raw(&mut m, "macWorker", worker_html);
    for (key, value) in [
        ("cpu214BusyBar", &l["cpu_busy_pct"]),
        ("cpu214Bar", &l["load_per_core_pct"]),
        ("gpu214Bar", &l["gpu_pct"]),
        ("ram214Bar", &l["ram_used_pct"]),
        ("mitm214Bar", &l["mitm_f"]),
        ("cpuMacBar", &mac["cpu_busy_pct"]),
        ("gpuMacBar", &mac["gpu_pct"]),
        ("macRamBar", &mac["ram_used_pct"]),
        ("mitmMacBar", &mac["mitm_f"]),
        ("nvmeMacBar", &mac["nvme_cur"]),
    ] {
        put(
            &mut m,
            &format!("{key}Missing"),
            if value.is_number() { "false" } else { "true" },
        );
    }
    if !mac["cpu_busy_pct"].is_number() {
        put(&mut m, "cpuMacPct", "Unavailable");
    }
    if !l["cpu_busy_pct"].is_number() {
        put(&mut m, "cpu214Busy", "Unavailable");
    }
    for (device, suffix) in [(l, "214"), (mac, "Mac")] {
        if !device["gpu_pct"].is_number() {
            put(&mut m, &format!("gpu{suffix}Pct"), "Unavailable");
        }
        if !device["mitm_f"].is_number() {
            put(&mut m, &format!("mitm{suffix}Text"), "No checkpoint");
        }
    }
    if !mac["ram_used_pct"].is_number() {
        put(&mut m, "macRam", "Unavailable");
    }
    if !l["ram_used_gib"].is_number() {
        put(&mut m, "ram214Text", "Unavailable");
    }
    if !mac["nvme_cur"].is_number() {
        put(&mut m, "nvmeMacText", "No checkpoint");
    }
    raw(&mut m, "jacobWorker", jacob_worker(d));
    raw(&mut m, "netCanvas", topology(d));
    raw(&mut m, "sparkCanvas", spark(d));
    // Substitute only template tokens, never recursively interpret feed contents.
    let path = std::env::var_os("SWARM_VIS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .join("index.html");
    let template =
        std::fs::read_to_string(path).unwrap_or_else(|_| include_str!("../index.html").to_owned());
    let mut html = String::with_capacity(template.len() + 16000);
    let mut rest = template.as_str();
    while let Some(start) = rest.find("{{") {
        html.push_str(&rest[..start]);
        rest = &rest[start + 2..];
        if let Some(end) = rest.find("}}") {
            html.push_str(m.get(&rest[..end]).map(String::as_str).unwrap_or("—"));
            rest = &rest[end + 2..];
        } else {
            html.push_str("{{");
            break;
        }
    }
    html.push_str(rest);
    html
}

struct Node {
    x: f64,
    y: f64,
    label: String,
    sub: String,
    detail: String,
    color: &'static str,
    online: bool,
    load: Option<f64>,
}
fn topology(d: &Value) -> String {
    let mac = &d["macbook"];
    let hub = &d["linux214"];
    let up = d["iroh_ok"].as_bool().unwrap_or(false);
    let host_detail = |v: &Value| {
        format!(
            "System load {} / {} cores · RAM {} / {} GiB · GPU busy {}",
            txt(&v["loadavg"][0]),
            txt(&v["cpu_cores"]),
            txt(&v["ram_used_gib"]),
            txt(&v["ram_total_gib"]),
            gpu_reading(v)
        )
    };
    let mut nodes = vec![
        Node {
            x: 220.0,
            y: 270.0,
            label: "MacBook M2 Max".into(),
            sub: format!("CPU busy {} · signer", pct(&mac["cpu_busy_pct"])),
            detail: host_detail(mac),
            color: "#34d399",
            online: !mac.is_null(),
            load: mac["cpu_busy_pct"].as_f64(),
        },
        Node {
            x: 570.0,
            y: 270.0,
            label: hub["host"].as_str().unwrap_or("Linux hub").into(),
            sub: format!(
                "Load {} / {} cores",
                txt(&hub["loadavg"][0]),
                txt(&hub["cpu_cores"])
            ),
            detail: host_detail(hub),
            color: "#38bdf8",
            online: up,
            load: hub["load_per_core_pct"].as_f64(),
        },
        Node {
            x: 170.0,
            y: 95.0,
            label: "Gemini LLM Fleet".into(),
            sub: format!("{} workers", rows(&d["workers"]).len()),
            detail: "Local LLM prover workers".into(),
            color: "#e879f9",
            online: rows(&d["workers"]).iter().any(|w| w["status"] == "working"),
            load: None,
        },
        Node {
            x: 480.0,
            y: 95.0,
            label: "lefttosolve.com".into(),
            sub: format!("{} local receipts", count(&d["total_receipts"])),
            detail: "API submissions · credit @faddat".into(),
            color: "#34d399",
            online: !d["feeds"]["site"]["value"].is_null()
                && !d["feeds"]["site"]["stale"].as_bool().unwrap_or(false),
            load: None,
        },
        Node {
            x: 790.0,
            y: 270.0,
            label: "NVMe / shared memory".into(),
            sub: format!("{} prime search", compact(&hub["nvme_cur"])),
            detail: "Local storage on Linux .214".into(),
            color: "#fbbf24",
            online: up && !hub["nvme_cur"].is_null(),
            load: None,
        },
    ];
    let mut links: Vec<(usize, usize, String)> = vec![
        (0, 1, format!("IROH QUIC · {} ms", txt(&d["iroh_rtt_ms"]))),
        (0, 2, "LLM API".into()),
        (0, 3, "SIGNED SUBMISSION".into()),
        (1, 4, "MMAP / SHM".into()),
    ];
    let mut extra = 0;
    if let Some(peers) = d["peers"].as_object() {
        for (name, p) in peers {
            if name == "macbook-m2-max" || Some(name.as_str()) == hub["host"].as_str() {
                continue;
            }
            let cores = n(&p["cpu_cores"]).max(1.0);
            let load = p["cpu_busy_pct"]
                .as_f64()
                .or_else(|| p["load_1m"].as_f64().map(|v| v / cores * 100.0))
                .or_else(|| p["cpu_pct"].as_f64());
            let index = nodes.len();
            nodes.push(Node {
                x: 140.0 + (extra % 4) as f64 * 205.0,
                y: 440.0 + (extra / 4) as f64 * 140.0,
                label: name.clone(),
                sub: if p["cpu_busy_pct"].is_number() {
                    format!("CPU busy · {}", pct(&p["cpu_busy_pct"]))
                } else if let Some(avg) = p["load_1m"]
                    .as_f64()
                    .or_else(|| p["cpu_pct"].as_f64().map(|pct| pct * cores / 100.0))
                {
                    format!("Load {avg:.1} / {} cores", txt(&p["cpu_cores"]))
                } else {
                    txt(&p["status"])
                },
                detail: format!(
                    "{} · RAM {} / {} GiB · GPU {} {}",
                    name,
                    txt(&p["ram_used_gib"]),
                    txt(&p["ram_gib"]),
                    gpu_reading(p),
                    txt(&p["gpu"])
                ),
                color: if p["tier"] == "public" {
                    "#f59e0b"
                } else {
                    "#34d399"
                },
                online: true,
                load,
            });
            links.push((index, 1, "IROH QUIC".into()));
            extra += 1;
        }
    }
    let public = rows(&d["public_protocol"]["public_nodes"]);
    for p in public {
        let label = txt(p.get("handle").unwrap_or(&p["node_id"]));
        if nodes.iter().any(|n| n.label == label) {
            continue;
        }
        let index = nodes.len();
        nodes.push(Node {
            x: 140.0 + (extra % 4) as f64 * 205.0,
            y: 440.0 + (extra / 4) as f64 * 140.0,
            label,
            sub: format!(
                "{} leases · {} submits",
                count(&p["leases_count"]),
                count(&p["submissions_count"])
            ),
            detail: format!("Public BYO-LLM · provider {}", txt(&p["llm_provider"])),
            color: "#f59e0b",
            online: true,
            load: None,
        });
        links.push((index, 1, "PUBLIC RELAY".into()));
        extra += 1;
    }
    if public.is_empty() {
        let index = nodes.len();
        nodes.push(Node {
            x: 790.0,
            y: 95.0,
            label: "Public BYO-LLM Gate".into(),
            sub: format!(
                "{} curated roots",
                count(&d["public_protocol"]["public_queue_depth"])
            ),
            detail: "Contributor API keys remain on contributor machines".into(),
            color: "#f59e0b",
            online: up,
            load: None,
        });
        links.push((index, 1, "PUBLIC RELAY".into()));
    }
    let height = if extra == 0 {
        540
    } else {
        (extra - 1) / 4 * 140 + 560
    };
    let mut svg=format!("<svg id=\"netCanvas\" viewBox=\"0 0 920 {height}\" role=\"img\" aria-label=\"Live Iroh topology, hover nodes for telemetry\"><defs><pattern id=\"grid\" width=\"28\" height=\"28\" patternUnits=\"userSpaceOnUse\"><path d=\"M28 0H0V28\" fill=\"none\" stroke=\"#23354b\" stroke-opacity=\".25\"/></pattern></defs><rect width=\"920\" height=\"{height}\" fill=\"url(#grid)\"/>");
    for (i, (a, b, label)) in links.iter().enumerate() {
        let a = &nodes[*a];
        let b = &nodes[*b];
        let active = a.online && b.online;
        let color = if active { a.color } else { "#475569" };
        let cx = (a.x + b.x) / 2.0;
        let cy = (a.y + b.y) / 2.0 - 28.0;
        let path = format!("M{} {} Q{cx} {cy} {} {}", a.x, a.y, b.x, b.y);
        let _=write!(svg,"<path d=\"{path}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"1.6\" opacity=\".45\"{} />",if active{""}else{" stroke-dasharray=\"5 6\""});
        if active {
            let _=write!(svg,"<path class=\"packet\" style=\"animation-delay:-{}s\" d=\"{path}\" pathLength=\"100\" fill=\"none\" stroke=\"{color}\" stroke-width=\"3\" stroke-dasharray=\"2 98\"/>",i%4);
        }
        let y = (a.y + b.y) / 2.0 - 14.0;
        let _ = write!(
            svg,
            "<text x=\"{cx}\" y=\"{y}\" class=\"edge-label\" fill=\"{color}\">{}</text>",
            esc(label)
        );
    }
    for node in nodes {
        let color = if node.online { node.color } else { "#64748b" };
        let x = node.x;
        let y = node.y;
        let state = node
            .load
            .map(|v| format!("{v:.0}%"))
            .unwrap_or_else(|| if node.online { "SEEN" } else { "—" }.into());
        let _ = write!(
            svg,
            "<g class=\"mesh-node\" tabindex=\"0\"><title>{}: {}</title>",
            esc(&node.label),
            esc(&node.detail)
        );
        if node.online {
            let _=write!(svg,"<circle class=\"halo\" cx=\"{x}\" cy=\"{y}\" r=\"42\" fill=\"{color}\" opacity=\".1\"/>");
        }
        let _=write!(svg,"<circle cx=\"{x}\" cy=\"{y}\" r=\"30\" fill=\"#0b1324\" stroke=\"{color}\" stroke-width=\"2\"/>");
        if let Some(load) = node.load {
            let _=write!(svg,"<circle cx=\"{x}\" cy=\"{y}\" r=\"35\" fill=\"none\" stroke=\"{color}\" stroke-width=\"3\" pathLength=\"100\" stroke-dasharray=\"{} 100\" transform=\"rotate(-90 {x} {y})\"/>",load.clamp(0.0,100.0));
        }
        let label: String = if node.label.chars().count() > 27 {
            node.label.chars().take(24).chain("…".chars()).collect()
        } else {
            node.label
        };
        let _=write!(svg,"<text x=\"{x}\" y=\"{}\" fill=\"{color}\" class=\"node-value\">{state}</text><text x=\"{x}\" y=\"{}\" fill=\"#e2e8f0\" class=\"node-label\">{}</text><text x=\"{x}\" y=\"{}\" fill=\"#94a3b8\" class=\"node-sub\">{}</text></g>",y+4.0,y+52.0,esc(&label),y+67.0,esc(&node.sub));
    }
    svg.push_str("</svg>");
    svg
}
fn spark(d: &Value) -> String {
    let history = rows(&d["history"]);
    let mut out=String::from("<svg class=\"spark\" viewBox=\"0 0 400 96\" role=\"img\" aria-label=\"Load, GPU and memory history\"><path d=\"M0 20H400M0 48H400M0 76H400\" stroke=\"#23354b\"/>");
    if history.len() < 2 {
        out.push_str("<text x=\"10\" y=\"50\" fill=\"#94a3b8\" font-size=\"12\">Collecting telemetry history…</text>");
    } else {
        for (key, color) in [("cpu", "#38bdf8"), ("gpu", "#fbbf24"), ("ram", "#34d399")] {
            let mut path = String::new();
            let mut first = true;
            for (i, v) in history.iter().enumerate() {
                if let Some(value) = v[key].as_f64() {
                    let _ = write!(
                        path,
                        "{} {:.1} {:.1} ",
                        if first { 'M' } else { 'L' },
                        i as f64 * 400.0 / (history.len() - 1) as f64,
                        88.0 - value.clamp(0.0, 100.0) * 0.76
                    );
                    first = false
                } else {
                    first = true
                }
            }
            let _ = write!(
                out,
                "<path d=\"{path}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2\"/>"
            );
        }
    }
    out.push_str("<text x=\"8\" y=\"12\" fill=\"#38bdf8\" font-size=\"10\">Mac CPU</text><text x=\"90\" y=\"12\" fill=\"#fbbf24\" font-size=\"10\">GPU</text><text x=\"140\" y=\"12\" fill=\"#34d399\" font-size=\"10\">RAM</text></svg>");
    out
}

fn worker_progress(label: &str, checkpoint: &Value, status: &Value) -> String {
    if checkpoint.is_null() {
        return format!(
            "<div class=\"worker-progress\"><b>{}</b> · checkpoint unavailable</div>",
            esc(&label.to_uppercase())
        );
    }
    let start = n(&checkpoint["start"]);
    let end = n(&checkpoint["end"]);
    let next = n(&checkpoint["next"]);
    let progress = if end > start {
        ((next - start) / (end - start) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let missing = !(checkpoint["start"].is_number()
        && checkpoint["end"].is_number()
        && checkpoint["next"].is_number()
        && end > start);
    let progress_text = if missing {
        "completion unavailable".into()
    } else {
        format!("{progress:.1}% complete")
    };
    let fresh = if status["stale"].as_bool() == Some(true) {
        "stale checkpoint"
    } else if status["stale"].as_bool() == Some(false) {
        "recent checkpoint"
    } else {
        "freshness unavailable"
    };
    let depth_note = screen_depth_note(label, &checkpoint["task"]);
    format!("<div class=\"worker-progress\"><b>{}</b> · {}{depth_note}<br>Cursor {} / {} · {progress_text}<div class=\"meter-track\"><div class=\"meter-fill\" data-missing=\"{missing}\" style=\"width:{progress:.2}%;background:var(--cyan)\"></div></div><span class=\"worker-note\">{} · {}s old</span></div>",esc(&label.to_uppercase()),esc(&txt(&checkpoint["task"])),esc(&count(&checkpoint["next"])),esc(&count(&checkpoint["end"])),fresh,esc(&txt(&status["age_seconds"])))
}

fn screen_depth_note(engine: &str, task: &Value) -> String {
    if task.as_str() != Some("oeis-a085053") {
        return String::new();
    }
    let depth = if engine.eq_ignore_ascii_case("cpu") {
        4096
    } else if engine.eq_ignore_ascii_case("gpu") {
        512
    } else {
        return String::new();
    };
    format!("<div class=\"worker-note\">OEIS A085053 · {} bounded screen · k ≤ {depth}. Candidate screening only; full predicate not verified.</div>",esc(&engine.to_uppercase()))
}

fn jacob_worker(d: &Value) -> String {
    let peer = &d["peers"]["jacob-asrock-z690mitx"];
    if peer.is_null() {
        return "<p>No current Jacob heartbeat reported by the hub.</p><p class=\"worker-note\">Temperature, device usage and lease progress unavailable.</p>".into();
    }
    let mut out=format!("<div><b>{}</b> · {}</div><div class=\"worker-note\">Heartbeat {} · mode {}. Presence alone does not confirm computation.</div>",esc(&txt(&peer["peer"])),esc(&txt(&peer["status"])),age(&peer["last_seen"]),esc(&txt(&peer["mode"])));
    let temperature = peer["package_celsius"]
        .as_f64()
        .map(|v| format!("{v:.1} °C"))
        .unwrap_or_else(|| "Unavailable".into());
    let busy = if peer["cpu_busy_pct"].is_number() {
        pct(&peer["cpu_busy_pct"])
    } else {
        "Unavailable".into()
    };
    let rate = peer["lease_rate_per_second"]
        .as_f64()
        .map(|v| format!("{v:.1} candidates/s"))
        .unwrap_or_else(|| "Unavailable".into());
    let throttle = if peer["package_throttle_count"].is_number() {
        count(&peer["package_throttle_count"])
    } else {
        "Unavailable".into()
    };
    let ram = if peer["ram_used_gib"].is_number() && peer["ram_gib"].is_number() {
        format!(
            "{:.1} / {:.1} GiB",
            n(&peer["ram_used_gib"]),
            n(&peer["ram_gib"])
        )
    } else {
        "Unavailable".into()
    };
    let load = if peer["load_1m"].is_number() {
        format!(
            "{} / {} cores",
            txt(&peer["load_1m"]),
            txt(&peer["cpu_cores"])
        )
    } else {
        "Unavailable".into()
    };
    out.push_str("<div class=\"peer-metrics\">");
    for (label, value) in [
        ("CPU busy · whole device", busy),
        ("GPU utilization", gpu_reading(peer)),
        ("CPU package", temperature),
        ("System load", load),
        ("RAM · whole device", ram),
        ("Saved lease cursor rate", rate),
        ("Thermal throttle events · cumulative", throttle),
    ] {
        let _ = write!(
            out,
            "<div><span>{}</span><b>{}</b></div>",
            esc(label),
            esc(&value)
        );
    }
    out.push_str("</div>");
    if let Some(scope) = peer["gpu_scope"].as_str() {
        let sample = peer["gpu_sample_seconds"]
            .as_f64()
            .map(|s| format!(" · sampled {s:.1}s"))
            .unwrap_or_default();
        let _ = write!(
            out,
            "<p class=\"worker-note\">GPU scope: {}{}.</p>",
            esc(scope),
            esc(&sample)
        );
    }
    let status =
        serde_json::json!({"stale":peer["lease_stale"],"age_seconds":peer["lease_age_seconds"]});
    out.push_str(&worker_progress("cpu", &peer["lease"], &status));
    let sample = peer["cpu_sample_seconds"]
        .as_f64()
        .map(|v| format!("{v:.1}s"))
        .unwrap_or_else(|| "unavailable".into());
    let _=write!(out,"<p class=\"worker-note\">CPU sample: {}. Rate compares saved cursors within one lease; it is unavailable until two recent samples. Throttle count is cumulative, not a current throttling signal.</p>",esc(&sample));
    out
}

#[cfg(test)]
mod gpu_display_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jacob_card_shows_gpu_estimate_scope_and_actual_idle() {
        let data = json!({"peers":{"jacob-asrock-z690mitx":{
            "peer":"jacob-asrock-z690mitx","gpu_pct":0,
            "gpu_source":"proc_fdinfo_drm_engine_delta","gpu_sample_seconds":15,
            "gpu_scope":"accessible Intel DRM clients; busiest engine/class"
        }}});
        let html = jacob_worker(&data);
        assert!(html.contains("GPU utilization"));
        assert!(html.contains("0% · accessible-client estimate"));
        assert!(html.contains("accessible Intel DRM clients; busiest engine/class"));
        assert!(html.contains("sampled 15.0s"));
        assert!(!html.contains("GPU busy · whole device"));
    }

    #[test]
    fn missing_gpu_never_displays_zero_or_process_share() {
        assert_eq!(
            gpu_reading(&json!({"gpu_pct":null,"gpu_process":{"percent":150}})),
            "Unavailable"
        );
        assert_eq!(
            gpu_reading(&json!({"gpu_pct":12.5,"gpu_source":"sysfs gpu_busy_percent"})),
            "12.5%"
        );
    }

    #[test]
    fn hub_estimate_never_uses_whole_device_label() {
        let html = render(
            &json!({"linux214":{
                "gpu_pct":22,"gpu_source":"proc_fdinfo_drm_engine_delta",
                "gpu_scope":"accessible Intel DRM clients; busiest engine/class"
            }}),
            "all",
        );
        assert!(html.contains("GPU · accessible Intel DRM clients; busiest engine/class"));
        assert!(!html.contains("GPU busy · whole device"));
    }
}
