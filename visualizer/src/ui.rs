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
        if feed["stale"].as_bool().unwrap_or(false) {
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
    let period = if period == "week" { "week" } else { "all" };
    let mut m = BTreeMap::new();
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
    put(&mut m, "kpiFps", "5s live");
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
                pct(&v["gpu_pct"])
            } else if v["gpu_active"].as_bool().unwrap_or(false) {
                "ACTIVE · % unavailable".into()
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
        format!("{active}/{} working", workers.len()),
    );
    let mut out = String::new();
    for w in workers {
        let _=write!(out,"<div class=\"worker-item {}\"><div><div class=\"prob-tag\">{}</div><div class=\"arm-tag\">{} · {}</div></div><span>{}</span></div>",if w["status"]=="working"{"working"}else{"idle"},esc(&txt(&w["problem"])),esc(&txt(&w["model"])),esc(&txt(&w["id"])),esc(&txt(&w["status"])));
    }
    raw(&mut m, "workersList", out);
    raw(&mut m,"zeroTokenStats",format!("<div><b>Metal search:</b> {}</div><div><b>UHD 770 GPU:</b> {}</div><div><b>NVMe:</b> Linux {} · Mac {}</div><div><b>Iroh leases:</b> {} · <b>Hits:</b> {}</div>",if mac["gpu_active"].as_bool().unwrap_or(false){"recent progress"}else{"no recent progress"},if l["gpu_active"].as_bool().unwrap_or(false){"recent progress"}else{"no recent progress"},esc(&compact(&l["nvme_cur"])),esc(&compact(&mac["nvme_cur"])),esc(&count(&d["leases_issued"])),esc(&count(&d["hits_count"]))));
    let mut out = String::new();
    for r in receipts {
        let id = txt(&r["id"]);
        let _=write!(out,"<a class=\"receipt-row\" href=\"https://lefttosolve.com/p/{}\" target=\"_blank\" rel=\"noopener\"><span class=\"pid\">{}</span><time>{}</time><span class=\"seq\">#{}</span></a>",url(&id),esc(&id),age(&r["ts"]),esc(&txt(&r["seq"])));
    }
    raw(&mut m, "receiptList", out);
    let peers = d["peers"].as_object();
    let online = d["iroh_ok"].as_bool().unwrap_or(false);
    let total = usize::from(online)
        + peers.map_or(0, |v| v.len())
        + p["public_nodes_online"].as_u64().unwrap_or(0) as usize;
    put(
        &mut m,
        "stageNetTitle",
        format!("LIVE IROH P2P MESH — {total} CONNECTED NODES"),
    );
    put(
        &mut m,
        "stageRtt",
        format!("IROH RTT: {} ms", txt(&d["iroh_rtt_ms"])),
    );
    put(&mut m, "peerCountBadge", format!("{total} live nodes"));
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
    if let Some(peers) = peers {
        for name in peers.keys() {
            let _ = write!(
                out,
                "<div><b style=\"color:#34d399\">●</b> {} ↔ Linux .214 · Iroh QUIC</div>",
                esc(name)
            );
        }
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
    let worker = &d["mac_worker"];
    let lease = &worker["lease"];
    let sextic = &worker["sextic"];
    let mut worker_html = String::new();
    if worker["available"].as_bool().unwrap_or(false) {
        let _=write!(worker_html,"<div><b>Lease cursor</b> {} · {}</div><div><b>Sextic</b> epoch {} · f={} / {}</div><div>Checkpoint {} · {} recent events</div>",esc(&count(&lease["next"])),age(&worker["lease_updated"]),esc(&count(&sextic["epoch"])),esc(&count(&sextic["f"])),esc(&count(&sextic["max_f"])),age(&worker["sextic_updated"]),rows(&worker["recent_events"]).len());
    } else {
        worker_html.push_str("Waiting for native worker checkpoints");
    }
    raw(&mut m, "macWorker", worker_html);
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
            "Load {} / {} cores · RAM {} / {} GiB · GPU {}",
            txt(&v["loadavg"][0]),
            txt(&v["cpu_cores"]),
            txt(&v["ram_used_gib"]),
            txt(&v["ram_total_gib"]),
            pct(&v["gpu_pct"])
        )
    };
    let mut nodes = vec![
        Node {
            x: 220.0,
            y: 270.0,
            label: "MacBook M2 Max".into(),
            sub: "LOCAL · SOLE SIGNER".into(),
            detail: host_detail(mac),
            color: "#34d399",
            online: !mac.is_null(),
            load: mac["cpu_busy_pct"].as_f64(),
        },
        Node {
            x: 570.0,
            y: 270.0,
            label: "Linux .214 Hub".into(),
            sub: "IROH QUIC · WORKER HUB".into(),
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
            let load = p["cpu_pct"]
                .as_f64()
                .or_else(|| p["load_1m"].as_f64().map(|v| v / cores * 100.0));
            let index = nodes.len();
            nodes.push(Node {
                x: 140.0 + (extra % 4) as f64 * 205.0,
                y: 440.0 + (extra / 4) as f64 * 140.0,
                label: name.clone(),
                sub: format!("{} · {} cores", txt(&p["status"]), txt(&p["cpu_cores"])),
                detail: format!(
                    "{} · RAM {} / {} GiB · GPU {} {}",
                    name,
                    txt(&p["ram_used_gib"]),
                    txt(&p["ram_gib"]),
                    pct(&p["gpu_pct"]),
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
            .unwrap_or_else(|| if node.online { "UP" } else { "IDLE" }.into());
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
