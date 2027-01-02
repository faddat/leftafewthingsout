//! Dashboard markup and SVG are rendered in Rust with progressive SSE live updates
//! and graceful `<noscript>` refresh fallback when JS/SSE is disabled.
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

/// Heartbeat age threshold (seconds) above which a known peer triggers a dead-man alert.
pub const DEAD_MAN_PEER_AGE_SECS: f64 = 300.0;
const STALE_PEER_AGE_SECS: f64 = 75.0;

#[derive(Debug, Clone, PartialEq)]
pub struct PeerAlert {
    pub peer: String,
    pub age_seconds: Option<f64>,
    pub status: String,
    pub dead_man: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashboardStatusSummary {
    pub active_cursor_workers: u64,
    pub stale_peers: Vec<PeerAlert>,
    pub dead_man_peers: Vec<PeerAlert>,
    pub unverified_screening_candidates: u64,
    pub hits_count: u64,
    pub pending_verifications: u64,
    pub verified_receipts: u64,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn peer_heartbeat_age(peer: &Value, ref_ts: f64) -> Option<f64> {
    peer["age_seconds"]
        .as_f64()
        .or_else(|| peer["sample_age_seconds"].as_f64())
        .filter(|a| a.is_finite() && *a >= 0.0)
        .or_else(|| {
            peer["last_seen"]
                .as_f64()
                .filter(|t| t.is_finite() && *t > 0.0)
                .map(|t| (ref_ts - t).max(0.0))
        })
}

fn format_age_seconds(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m {}s", total / 60, total % 60)
    } else {
        format!("{}h {}m", total / 3600, (total % 3600) / 60)
    }
}

fn peer_advancing_cursor(peer: &Value, ref_ts: f64) -> bool {
    let age = peer_heartbeat_age(peer, ref_ts);
    let online = peer["online"]
        .as_bool()
        .unwrap_or_else(|| peer["stale"] != true && age.is_some_and(|a| a <= STALE_PEER_AGE_SECS));
    if !online {
        return false;
    }
    peer["lease_stale"] == false
        || peer["lease_rate_per_second"]
            .as_f64()
            .is_some_and(|rate| rate.is_finite() && rate > 0.0)
}

pub fn summarize_status(d: &Value) -> DashboardStatusSummary {
    let ref_ts = d["ts"]
        .as_f64()
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or_else(now_secs);

    let mut active_cursor_workers = 0u64;
    let hub = &d["linux214"];
    let hub_host = hub["host"].as_str().filter(|s| !s.is_empty());
    for key in ["cpu", "gpu", "ram", "mixed"] {
        let status = &hub["rust_worker_status"][key];
        let active = status["active"]
            .as_bool()
            .unwrap_or_else(|| status["stale"] == false && hub["rust_workers"][key].is_object());
        if active {
            active_cursor_workers += 1;
        }
    }
    for key in ["cpu", "gpu"] {
        let engine = &d["mac_worker"][key];
        if engine["active"] == true && engine["progress"].is_object() {
            active_cursor_workers += 1;
        }
    }

    let mut stale_peers = Vec::new();
    let mut dead_man_peers = Vec::new();
    let mut seen_stale = BTreeSet::new();

    if let Some(peers) = d["peers"].as_object() {
        let mut names: Vec<&String> = peers.keys().collect();
        names.sort();
        for name in names {
            let peer = &peers[name];
            if name != "macbook-m2-max"
                && hub_host != Some(name.as_str())
                && peer_advancing_cursor(peer, ref_ts)
            {
                active_cursor_workers += 1;
            }
            let age = peer_heartbeat_age(peer, ref_ts);
            let dead_man = age.is_some_and(|a| a > DEAD_MAN_PEER_AGE_SECS);
            let is_stale = dead_man
                || peer["online"] == false
                || peer["stale"] == true
                || peer["telemetry_stale"] == true
                || age.is_some_and(|a| a > STALE_PEER_AGE_SECS);
            if is_stale {
                let status_label = peer["status"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if dead_man { "offline" } else { "stale" })
                    .to_string();
                let alert = PeerAlert {
                    peer: name.clone(),
                    age_seconds: age,
                    status: status_label,
                    dead_man,
                };
                if dead_man {
                    dead_man_peers.push(alert.clone());
                }
                stale_peers.push(alert);
                seen_stale.insert(name.clone());
            }
        }
    }

    if let Some(machines) = d["fleet"]["machines"].as_object() {
        let mut names: Vec<&String> = machines.keys().collect();
        names.sort();
        for name in names {
            if seen_stale.contains(name) {
                continue;
            }
            let machine = &machines[name];
            let age = peer_heartbeat_age(machine, ref_ts);
            let dead_man = age.is_some_and(|a| a > DEAD_MAN_PEER_AGE_SECS);
            if machine["online"] == false || dead_man {
                let alert = PeerAlert {
                    peer: name.clone(),
                    age_seconds: age,
                    status: if dead_man { "offline" } else { "stale" }.into(),
                    dead_man,
                };
                if dead_man {
                    dead_man_peers.push(alert.clone());
                }
                stale_peers.push(alert);
                seen_stale.insert(name.clone());
            }
        }
    }

    let hits_count = d["hits_count"].as_u64().unwrap_or(0);
    let pending_verifications = d["public_protocol"]["public_pending_verifications"]
        .as_u64()
        .unwrap_or(0);
    let unverified_screening_candidates = hits_count.saturating_add(pending_verifications);
    let verified_receipts = d["total_receipts"]
        .as_u64()
        .unwrap_or_else(|| rows(&d["recent_receipts"]).len() as u64);

    DashboardStatusSummary {
        active_cursor_workers,
        stale_peers,
        dead_man_peers,
        unverified_screening_candidates,
        hits_count,
        pending_verifications,
        verified_receipts,
    }
}

/// Build the structured JSON payload served by `GET /api/status` and streamed by `GET /api/events`.
pub fn status_json(d: &Value) -> Value {
    let summary = summarize_status(d);
    let ref_ts = d["ts"]
        .as_f64()
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or_else(now_secs);
    let iroh_ok = d["iroh_ok"].as_bool().unwrap_or(false);
    let fleet = &d["fleet"];
    let linux = &d["linux214"];
    let mac = &d["macbook"];
    let public = &d["public_protocol"];

    let stale_peer_rows: Vec<Value> = summary
        .dead_man_peers
        .iter()
        .map(|p| {
            json!({
                "peer": p.peer,
                "age_seconds": p.age_seconds.map(|a| (a * 10.0).round() / 10.0),
                "age_human": p.age_seconds.map(format_age_seconds),
                "status": p.status,
                "dead_man": p.dead_man,
            })
        })
        .collect();

    let mut peer_rows = Vec::new();
    if let Some(peers) = d["peers"].as_object() {
        let mut names: Vec<&String> = peers.keys().collect();
        names.sort();
        for name in names {
            let p = &peers[name];
            let age = peer_heartbeat_age(p, ref_ts);
            let dead_man = age.is_some_and(|a| a > DEAD_MAN_PEER_AGE_SECS);
            let online = p["online"] == true && !dead_man;
            peer_rows.push(json!({
                "peer": name,
                "online": online,
                "stale": !online,
                "dead_man": dead_man,
                "cursor_advancing": peer_advancing_cursor(p, ref_ts),
                "age_seconds": age.map(|a| (a * 10.0).round() / 10.0),
                "status": p["status"],
                "cpu_busy_pct": p["cpu_busy_pct"].as_f64().or_else(|| p["cpu_pct"].as_f64()),
                "gpu_pct": p["gpu_pct"],
                "ram_used_pct": p["ram_used_pct"],
            }));
        }
    }

    let fleet_online = fleet["online"].as_u64().unwrap_or(0);
    let fleet_expected = fleet["expected"].as_u64();
    let fleet_summary = match fleet_expected {
        Some(exp) => format!("{fleet_online} of {exp} machines online"),
        None => format!("{fleet_online} machines online"),
    };

    json!({
        "ok": iroh_ok,
        "ts": d["ts"].as_u64().unwrap_or(ref_ts as u64),
        "iroh_ok": iroh_ok,
        "iroh_rtt_ms": d["iroh_rtt_ms"],
        "iroh_version": d["iroh_version"].as_str().unwrap_or("2.0"),
        "dead_man_threshold_seconds": DEAD_MAN_PEER_AGE_SECS as u64,
        "dead_man_alert": {
            "active": !summary.dead_man_peers.is_empty(),
            "threshold_seconds": DEAD_MAN_PEER_AGE_SECS as u64,
            "stale_peers": stale_peer_rows,
        },
        "badges": {
            "active_workers": summary.active_cursor_workers,
            "stale_peers": summary.stale_peers.len() as u64,
            "unverified_screening_candidates": summary.unverified_screening_candidates,
            "verified_receipts": summary.verified_receipts,
        },
        "kpis": {
            "audit_pts": d["v2_summary"]["liquid_pts"],
            "audit_roots": d["v2_summary"]["roots"],
            "total_receipts": summary.verified_receipts,
            "public_nodes_online": public["public_nodes_online"].as_u64().unwrap_or(0),
            "leases_issued": d["leases_issued"].as_u64().unwrap_or(0),
            "hits_count": summary.hits_count,
            "pending_verifications": summary.pending_verifications,
        },
        "fleet": {
            "online": fleet_online,
            "expected": fleet_expected,
            "missing": fleet["missing"],
            "summary": fleet_summary,
            "machines": fleet["machines"],
        },
        "peers": peer_rows,
        "machines": {
            "linux214": {
                "host": linux["host"],
                "load_1m": linux["loadavg"][0],
                "cpu_cores": linux["cpu_cores"],
                "load_per_core_pct": linux["load_per_core_pct"],
                "cpu_busy_pct": linux["cpu_busy_pct"],
                "gpu_pct": linux["gpu_pct"],
                "gpu_source": linux["gpu_source"],
                "ram_used_gib": linux["ram_used_gib"],
                "ram_total_gib": linux["ram_total_gib"],
                "ram_available_gib": linux["ram_available_gib"],
                "ram_used_pct": linux["ram_used_pct"],
                "mitm_f": linux["mitm_f"],
                "telemetry_stale": linux["telemetry_stale"],
            },
            "macbook": {
                "host": mac["host"],
                "load_1m": mac["loadavg"][0],
                "cpu_busy_pct": mac["cpu_busy_pct"],
                "gpu_pct": mac["gpu_pct"],
                "ram_used_pct": mac["ram_used_pct"],
                "ram_total_gib": mac["ram_total_gib"],
                "nvme_cur": mac["nvme_cur"],
                "nvme_max": mac["nvme_max"],
                "mitm_f": mac["mitm_f"],
            },
        },
        "public_protocol": {
            "public_nodes_online": public["public_nodes_online"].as_u64().unwrap_or(0),
            "public_nodes_registered": public["public_nodes_registered"].as_u64().unwrap_or(0),
            "public_queue_depth": public["public_queue_depth"].as_u64().unwrap_or(0),
            "public_pending_verifications": summary.pending_verifications,
            "ledger_length": public["ledger_length"].as_u64().unwrap_or(0),
            "ledger_head_sha256": public["ledger_head_sha256"].as_str().unwrap_or(""),
        },
        "recent_receipts": d["recent_receipts"],
    })
}

fn dead_man_banner_html(summary: &DashboardStatusSummary) -> String {
    if summary.dead_man_peers.is_empty() {
        return "<div class=\"dead-man-banner hidden\" id=\"deadManBanner\" role=\"alert\" aria-live=\"assertive\" hidden></div>".into();
    }
    let mut details = String::new();
    for (i, peer) in summary.dead_man_peers.iter().enumerate() {
        if i > 0 {
            details.push_str(" · ");
        }
        let age_desc = peer
            .age_seconds
            .map(|a| format!("{} ({}s silent)", format_age_seconds(a), a.round() as u64))
            .unwrap_or_else(|| "age unknown".into());
        let _ = write!(
            details,
            "<code>{}</code> {}",
            esc(&peer.peer),
            esc(&age_desc)
        );
    }
    format!(
        "<div class=\"dead-man-banner\" id=\"deadManBanner\" role=\"alert\" aria-live=\"assertive\">\
         <span class=\"dead-man-title\">⚠ DEAD-MAN PEER ALERT (&gt;300s heartbeat silence)</span>\
         <span class=\"dead-man-detail\">{details}</span>\
         </div>"
    )
}

fn badge_strip_html(summary: &DashboardStatusSummary, live: bool) -> String {
    let stale_count = summary.stale_peers.len() as u64;
    let live_pill = if live {
        "<span class=\"status-badge badge-live\" id=\"badgeLiveStream\" title=\"Streaming updates via /api/events SSE with /api/status fallback\">● Live SSE</span>"
    } else {
        "<span class=\"status-badge badge-paused\" id=\"badgeLiveStream\">⏸ Updates Paused</span>"
    };
    format!(
        "<div class=\"badge-strip\" id=\"statusBadgeStrip\" role=\"region\" aria-label=\"Swarm telemetry categories\">\
         <span class=\"status-badge badge-active\" id=\"badgeActiveWorkers\" data-category=\"active-workers\">\
           <span class=\"badge-dot\"></span>\
           <strong id=\"badgeActiveWorkersCount\">{}</strong> Active Workers advancing cursors\
         </span>\
         <span class=\"status-badge badge-stale{}\" id=\"badgeStalePeers\" data-category=\"stale-peers\">\
           <span class=\"badge-dot\"></span>\
           <strong id=\"badgeStalePeersCount\">{}</strong> Stale / Offline Peers\
         </span>\
         <span class=\"status-badge badge-candidate\" id=\"badgeCandidates\" data-category=\"unverified-candidates\">\
           <span class=\"badge-dot\"></span>\
           <strong id=\"badgeCandidatesCount\">{}</strong> Unverified Screening Candidates\
         </span>\
         <span class=\"status-badge badge-verified\" id=\"badgeReceipts\" data-category=\"verified-receipts\">\
           <span class=\"badge-dot\"></span>\
           <strong id=\"badgeReceiptsCount\">{}</strong> Verified Left to Solve Receipts\
         </span>\
         {live_pill}\
         </div>",
        count(&Value::from(summary.active_cursor_workers)),
        if !summary.dead_man_peers.is_empty() {
            " badge-deadman"
        } else {
            ""
        },
        count(&Value::from(stale_count)),
        count(&Value::from(summary.unverified_screening_candidates)),
        count(&Value::from(summary.verified_receipts)),
    )
}

fn enhanced_css() -> &'static str {
    r##"<style id="lafto-enhanced-ui">
  .hud {
    grid-template-rows: auto auto minmax(146px, auto) minmax(530px, 1fr) minmax(164px, auto);
  }
  .status-strip-wrap {
    grid-column: 1 / -1;
    grid-row: 2;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .overview { grid-column: 1 / -1; grid-row: 3; }
  .left-col, .right-col, .center-stage { grid-row: 4; }
  .bottom-bar { grid-row: 5; }

  .dead-man-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px 14px;
    padding: 10px 14px;
    border-radius: 12px;
    background: rgba(190, 18, 60, 0.22);
    border: 1.5px solid #fb7185;
    color: #ffe4e6;
    font: 600 12px/1.45 system-ui, -apple-system, sans-serif;
  }
  .dead-man-banner.hidden { display: none; }
  .dead-man-title { font-weight: 800; letter-spacing: 0.3px; color: #fda4af; }
  .dead-man-detail code {
    padding: 1px 6px;
    border-radius: 5px;
    background: rgba(15, 23, 42, 0.45);
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  }

  .badge-strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .status-badge {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 10px;
    border-radius: 999px;
    font: 600 11px/1.3 system-ui, -apple-system, sans-serif;
    border: 1px solid transparent;
    white-space: nowrap;
  }
  .status-badge.inline-badge {
    padding: 2px 7px;
    font-size: 10px;
    margin-left: 6px;
    vertical-align: middle;
  }
  .badge-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: currentColor;
    flex-shrink: 0;
  }
  .badge-active {
    background: rgba(14, 165, 233, 0.16);
    border-color: rgba(56, 189, 248, 0.50);
    color: #7dd3fc;
  }
  .badge-stale {
    background: rgba(148, 163, 184, 0.16);
    border-color: rgba(148, 163, 184, 0.45);
    color: #cbd5e1;
  }
  .badge-stale.badge-deadman {
    background: rgba(244, 63, 94, 0.22);
    border-color: #fb7185;
    color: #fecdd3;
  }
  .badge-candidate {
    background: rgba(245, 158, 11, 0.16);
    border-color: rgba(251, 191, 36, 0.50);
    color: #fde68a;
  }
  .badge-verified {
    background: rgba(16, 185, 129, 0.16);
    border-color: rgba(52, 211, 153, 0.50);
    color: #6ee7b7;
  }
  .badge-live {
    margin-left: auto;
    background: rgba(16, 185, 129, 0.14);
    border-color: rgba(52, 211, 153, 0.40);
    color: #6ee7b7;
  }
  .badge-paused {
    margin-left: auto;
    background: rgba(148, 163, 184, 0.14);
    border-color: rgba(148, 163, 184, 0.35);
    color: #cbd5e1;
  }

  @media (prefers-color-scheme: dark) {
    :root {
      --bg: #05080f;
      --panel: #0c121e;
      --panel2: #0f172a;
      --text: #e2e8f0;
      --muted: #94a3b8;
    }
  }

  @media (prefers-color-scheme: light) {
    :root {
      --bg: #f1f5f9;
      --panel: #ffffff;
      --panel2: #f8fafc;
      --border: rgba(15, 23, 42, 0.14);
      --cyan: #0369a1;
      --emerald: #047857;
      --amber: #b45309;
      --gold: #b45309;
      --magenta: #a21caf;
      --rose: #be123c;
      --text: #0f172a;
      --muted: #475569;
    }
    html, body {
      background: linear-gradient(180deg, #f8fafc 0%, #e2e8f0 100%);
      color: var(--text);
    }
    .panel {
      background: var(--panel);
      border-color: #cbd5e1;
      box-shadow: 0 2px 10px rgba(15, 23, 42, 0.06);
    }
    .topbar { background: transparent; border: none; box-shadow: none; }
    .brand h1, .kpi .val, .prob-tag, .receipt-row .pid, .conn-list b,
    .pub-row b, .pub-lb-row .handle, .numbers b, .siteStats b, .peer-metrics b {
      color: #0f172a;
    }
    .brand span, .overview footer, .overview header span, .siteStats,
    .numbers, .numbers span, .conn-list, .pub-row, .stage-legend > span,
    #zeroTokenStats {
      color: #334155 !important;
    }
    .overview article {
      background: #ffffff;
      border-top: 3px solid var(--accent);
    }
    .score { --accent: #047857; }
    .activity { --accent: #0369a1; }
    .pulse { --accent: #6d28d9; }
    .siteStats { border-bottom-color: rgba(15, 23, 42, 0.10); }
    .tabs { background: #e2e8f0; }
    .period { color: #334155; }
    .period[aria-current="true"] { background: #047857; color: #ffffff; }
    .refresh-controls a {
      background: #ffffff;
      border-color: #94a3b8;
      color: #0f172a;
    }
    .center-stage {
      background: radial-gradient(circle at 50% 48%, #ffffff 0%, #e2e8f0 85%);
    }
    .stage-pill, .stage-legend {
      background: rgba(255, 255, 255, 0.92);
      border-color: #cbd5e1;
      color: #0f172a;
    }
    .worker-item, .peer-metrics > div {
      background: #f8fafc;
      border-color: #cbd5e1;
    }
    .receipt-row { background: rgba(4, 120, 87, 0.09); }
    .pub-lb-row { background: rgba(180, 83, 9, 0.09); }
    .rail { background: #cbd5e1; }
    .meter-track { background: rgba(15, 23, 42, 0.10); }
    .meter-track:has([data-missing="true"]) {
      background: repeating-linear-gradient(135deg, #e2e8f0 0 4px, #cbd5e1 4px 6px);
    }
    #netCanvas .node-label { fill: #0f172a; }
    #netCanvas .node-sub { fill: #475569; }
    #netCanvas .edge-label { stroke: #f8fafc; }
    .dead-man-banner {
      background: #fef2f2;
      border-color: #dc2626;
      color: #7f1d1d;
    }
    .dead-man-title { color: #b91c1c; }
    .dead-man-detail code { background: #fee2e2; color: #7f1d1d; }
    .badge-active { background: #e0f2fe; border-color: #38bdf8; color: #0369a1; }
    .badge-stale { background: #e2e8f0; border-color: #94a3b8; color: #334155; }
    .badge-stale.badge-deadman { background: #fee2e2; border-color: #ef4444; color: #991b1b; }
    .badge-candidate { background: #fef3c7; border-color: #f59e0b; color: #92400e; }
    .badge-verified { background: #d1fae5; border-color: #10b981; color: #065f46; }
    .badge-live { background: #d1fae5; border-color: #10b981; color: #065f46; }
    .badge-paused { background: #e2e8f0; border-color: #94a3b8; color: #334155; }
  }

  @media (max-width: 1150px) {
    .hud { grid-template-rows: auto auto auto auto auto auto; }
    .status-strip-wrap { grid-column: 1 / -1; grid-row: 2; }
    .overview { grid-column: 1 / -1; grid-row: 3; }
    .center-stage { grid-column: 1 / -1; grid-row: 4; min-height: 460px; }
    .left-col, .right-col { grid-row: 5; grid-column: auto; max-height: none; }
    .bottom-bar { grid-column: 1 / -1; grid-row: 6; }
  }

  @media (max-width: 768px) {
    .hud, .overview, .bottom-bar { display: flex; flex-direction: column; }
    .hud { padding: 8px; gap: 10px; }
    .topbar { padding: 8px; flex-wrap: wrap; gap: 10px; }
    .brand h1 { font-size: 20px; }
    .top-kpis {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      width: 100%;
      gap: 10px;
    }
    .kpi { text-align: left; }
    .kpi .val { font-size: 16px; }
    .badge-strip {
      display: grid;
      grid-template-columns: 1fr;
      gap: 6px;
    }
    .status-badge { white-space: normal; }
    .badge-live, .badge-paused { margin-left: 0; justify-self: start; }
    .dead-man-banner { flex-direction: column; align-items: flex-start; gap: 6px; }
    .center-stage { height: auto; min-height: 380px; max-width: 100%; overflow-x: auto; }
    #netCanvas { min-width: 560px; min-height: 360px; }
    .stage-header, .stage-legend { min-width: 0; width: calc(100% - 24px); }
    .peer-metrics { grid-template-columns: 1fr; }
    .refresh-controls { width: 100%; }
    .refresh-controls a { flex: 1; text-align: center; }
  }
</style>"##
}

fn live_sse_script() -> &'static str {
    r##"<script>
(function () {
  function byId(id) { return document.getElementById(id); }
  function setText(id, value) {
    var el = byId(id);
    if (el && value !== undefined && value !== null) { el.textContent = String(value); }
  }
  function fmtNum(v) {
    if (v === null || v === undefined) return "\u2014";
    return Number(v).toLocaleString();
  }
  function fmtPct(v) {
    return (typeof v === "number" && isFinite(v)) ? (v + "%") : "Unavailable";
  }
  function setBar(id, value) {
    var el = byId(id);
    if (!el) return;
    var ok = typeof value === "number" && isFinite(value);
    el.dataset.missing = ok ? "false" : "true";
    el.style.width = (ok ? Math.max(0, Math.min(100, value)) : 0).toFixed(2) + "%";
  }
  function renderDeadMan(alert) {
    var banner = byId("deadManBanner");
    var staleBadge = byId("badgeStalePeers");
    var active = !!(alert && alert.active && Array.isArray(alert.stale_peers) && alert.stale_peers.length > 0);
    if (staleBadge) {
      staleBadge.classList.toggle("badge-deadman", active);
    }
    if (!banner) return;
    banner.hidden = !active;
    banner.classList.toggle("hidden", !active);
    banner.replaceChildren();
    if (!active) return;
    var title = document.createElement("span");
    title.className = "dead-man-title";
    title.textContent = "\u26a0 DEAD-MAN PEER ALERT (>300s heartbeat silence)";
    var detail = document.createElement("span");
    detail.className = "dead-man-detail";
    alert.stale_peers.forEach(function (p, idx) {
      if (idx > 0) detail.appendChild(document.createTextNode(" \u00b7 "));
      var code = document.createElement("code");
      code.textContent = p.peer || "unknown";
      detail.appendChild(code);
      var ageText = p.age_human ? (" " + p.age_human + " (" + Math.round(p.age_seconds || 0) + "s silent)") : " age unknown";
      detail.appendChild(document.createTextNode(ageText));
    });
    banner.appendChild(title);
    banner.appendChild(detail);
  }
  function renderFleet(s) {
    var box = byId("connList");
    if (!box || !s.fleet || !s.fleet.machines) return;
    var frag = document.createDocumentFragment();
    var names = Object.keys(s.fleet.machines).sort();
    names.forEach(function (name) {
      var m = s.fleet.machines[name] || {};
      var row = document.createElement("div");
      var dot = document.createElement("b");
      dot.style.color = m.online ? "#34d399" : "#fb7185";
      dot.textContent = "\u25cf ";
      row.appendChild(dot);
      row.appendChild(document.createTextNode(
        name + " \u00b7 " + (m.role || "node") + " \u00b7 CPU " + fmtPct(m.cpu_pct) + " \u00b7 RAM " + fmtPct(m.ram_used_pct)
      ));
      var badge = document.createElement("span");
      badge.className = "status-badge inline-badge " + (m.online ? "badge-active" : "badge-stale");
      badge.textContent = m.online ? "Online" : "Stale / Offline";
      row.appendChild(badge);
      frag.appendChild(row);
    });
    if (names.length > 0) box.replaceChildren(frag);
  }
  function applyStatus(s) {
    if (!s || typeof s !== "object") return;
    setText("subStatus", "Iroh swarm \u00b7 signer M2 Max \u00b7 live SSE updated just now");
    if (s.kpis) {
      setText("kpiPts", fmtNum(s.kpis.audit_pts));
      setText("kpiRoots", fmtNum(s.kpis.audit_roots));
      setText("kpiReceipts", fmtNum(s.kpis.total_receipts));
      setText("kpiPublic", fmtNum(s.kpis.public_nodes_online));
    }
    if (s.badges) {
      setText("badgeActiveWorkersCount", fmtNum(s.badges.active_workers));
      setText("badgeStalePeersCount", fmtNum(s.badges.stale_peers));
      setText("badgeCandidatesCount", fmtNum(s.badges.unverified_screening_candidates));
      setText("badgeReceiptsCount", fmtNum(s.badges.verified_receipts));
    }
    renderDeadMan(s.dead_man_alert);
    if (s.fleet && s.fleet.summary) {
      setText("peerCountBadge", s.fleet.summary);
      setText("stageNetTitle", "IROH MESH \u00b7 HUB " + (s.iroh_ok ? "REACHABLE" : "UNAVAILABLE") + " \u00b7 " + s.fleet.summary);
    }
    setText("stageRtt", (typeof s.iroh_rtt_ms === "number" && s.iroh_rtt_ms > 0) ? ("IROH RTT: " + s.iroh_rtt_ms + " ms") : "RTT unavailable");
    setText("irohBadge", s.iroh_ok ? ("IROH v" + (s.iroh_version || "2.0") + " LIVE") : "RECONNECTING");
    if (s.public_protocol) {
      var pp = s.public_protocol;
      setText("pubOnlineBadge", fmtNum(pp.public_nodes_online) + " online / " + fmtNum(pp.public_nodes_registered) + " registered");
      setText("pubQueue", fmtNum(pp.public_queue_depth) + " curated roots");
      setText("pubLedger", fmtNum(pp.ledger_length) + " blocks");
      setText("pubHead", (pp.ledger_head_sha256 || "").slice(0, 12));
      setText("pubPending", fmtNum(pp.public_pending_verifications));
    }
    if (s.machines && s.machines.linux214) {
      var l = s.machines.linux214;
      setText("load214", "Load " + (l.load_1m !== null && l.load_1m !== undefined ? l.load_1m : "\u2014"));
      setText("cpu214Pct", (l.load_1m !== null && l.load_1m !== undefined ? l.load_1m : "\u2014") + " / " + (l.cpu_cores || "\u2014"));
      setBar("cpu214Bar", l.load_per_core_pct);
      setBar("gpu214Bar", l.gpu_pct);
      setBar("ram214Bar", l.ram_used_pct);
      if (typeof l.mitm_f === "number") {
        setText("mitm214Text", "f=" + fmtNum(l.mitm_f) + "/40k");
        setBar("mitm214Bar", l.mitm_f / 400.0);
      }
    }
    if (s.machines && s.machines.macbook) {
      var mac = s.machines.macbook;
      setText("loadMac", "Load " + (mac.load_1m !== null && mac.load_1m !== undefined ? mac.load_1m : "\u2014"));
      setText("cpuMacPct", fmtPct(mac.cpu_busy_pct));
      setBar("cpuMacBar", mac.cpu_busy_pct);
      setText("gpuMacPct", fmtPct(mac.gpu_pct));
      setBar("gpuMacBar", mac.gpu_pct);
      setBar("macRamBar", mac.ram_used_pct);
    }
    renderFleet(s);
    setText("kpiFps", "Live SSE");
    var livePill = byId("badgeLiveStream");
    if (livePill) { livePill.textContent = "\u25cf Live SSE"; }
  }
  function pollFallback() {
    fetch("/api/status", { cache: "no-store" })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (data) { if (data) applyStatus(data); })
      .catch(function () {});
  }
  if (typeof window.EventSource === "function") {
    var es = new EventSource("/api/events");
    es.onmessage = function (ev) {
      try { applyStatus(JSON.parse(ev.data)); } catch (_) {}
    };
    es.onerror = function () {
      setText("kpiFps", "Reconnecting\u2026");
      var livePill = byId("badgeLiveStream");
      if (livePill) { livePill.textContent = "\u25cb Reconnecting SSE"; }
    };
  } else {
    pollFallback();
    setInterval(pollFallback, 10000);
  }
})();
</script>"##
}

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
    let status_summary = summarize_status(d);
    let mut m = BTreeMap::new();
    raw(
        &mut m,
        "refreshMeta",
        if live {
            "<noscript><meta http-equiv=\"refresh\" content=\"30\" /></noscript>".into()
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
            "Pause live"
        } else {
            "Resume live"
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
    put(&mut m, "kpiFps", if live { "Live SSE" } else { "Paused" });
    put(&mut m, "cascadeBadge", "Verified Receipts");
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
    raw(&mut m,"zeroTokenStats",format!("<div><b>Metal search:</b> {}</div><div><b>UHD 770 GPU:</b> {}</div><div><b>NVMe:</b> Linux {} · Mac {}</div><div><b>Iroh leases:</b> {} · <b>Screening hits:</b> {} <span class=\"status-badge inline-badge badge-candidate\">Unverified Screening</span></div>",if mac["gpu_active"].as_bool().unwrap_or(false){"recent checkpoint / log"}else{"no recent checkpoint / log"},if l["gpu_active"].as_bool().unwrap_or(false){"recent checkpoint / log"}else{"no recent checkpoint / log"},esc(&compact(&l["nvme_cur"])),esc(&compact(&mac["nvme_cur"])),esc(&count(&d["leases_issued"])),esc(&count(&d["hits_count"]))));
    let mut out = String::new();
    for r in receipts {
        let id = txt(&r["id"]);
        let _=write!(out,"<a class=\"receipt-row\" href=\"https://lefttosolve.com/p/{}\" target=\"_blank\" rel=\"noopener\"><span class=\"pid\">{}</span><span class=\"status-badge inline-badge badge-verified\">Verified</span><time>{}</time><span class=\"seq\">#{}</span></a>",url(&id),esc(&id),age(&r["ts"]),esc(&txt(&r["seq"])));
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
    let dead_man_names: BTreeSet<&str> = status_summary
        .dead_man_peers
        .iter()
        .map(|p| p.peer.as_str())
        .collect();
    let mut out = String::new();
    if let Some(machines) = fleet["machines"].as_object() {
        for (name, machine) in machines {
            let is_dead_man = dead_man_names.contains(name.as_str());
            let (color, badge_class, badge_label) = if machine["online"] == true && !is_dead_man {
                ("#34d399", "badge-active", "Online")
            } else if is_dead_man {
                ("#fb7185", "badge-stale badge-deadman", "Dead-man &gt;300s")
            } else {
                ("#94a3b8", "badge-stale", "Stale / Offline")
            };
            let _ = write!(
                out,
                "<div><b style=\"color:{color}\">●</b> {} · {} · CPU {} · GPU {} · RAM {} <span class=\"status-badge inline-badge {badge_class}\">{badge_label}</span></div>",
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
        let (fresh_badge_class, fresh_label) = if engine["active"].as_bool() == Some(true) {
            ("badge-active", "Active · cursor advancing")
        } else {
            ("badge-stale", "Stale checkpoint")
        };
        let _ = write!(
            worker_html,
            "<div class=\"worker-progress\"><b>Rust {label}</b> <span class=\"status-badge inline-badge {fresh_badge_class}\">{fresh_label}</span><br>"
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
    let status_strip = format!(
        "<div class=\"status-strip-wrap\">{}{}</div>\n",
        dead_man_banner_html(&status_summary),
        badge_strip_html(&status_summary, live),
    );
    if let Some(pos) = html.find("</head>") {
        html.insert_str(pos, enhanced_css());
    }
    if let Some(pos) = html.find("<section class=\"overview\">") {
        html.insert_str(pos, &status_strip);
    } else if let Some(pos) = html.find("</body>") {
        html.insert_str(pos, &status_strip);
    }
    if live {
        if let Some(pos) = html.find("</body>") {
            html.insert_str(pos, live_sse_script());
        }
    }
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
    let (fresh, badge_class, badge_label) = if status["stale"].as_bool() == Some(true) {
        ("stale checkpoint", "badge-stale", "Stale")
    } else if status["stale"].as_bool() == Some(false) {
        (
            "recent checkpoint",
            "badge-active",
            "Active · cursor advancing",
        )
    } else {
        ("freshness unavailable", "badge-stale", "Unobserved")
    };
    let depth_note = screen_depth_note(label, &checkpoint["task"]);
    format!("<div class=\"worker-progress\"><b>{}</b> · {} <span class=\"status-badge inline-badge {badge_class}\">{badge_label}</span>{depth_note}<br>Cursor {} / {} · {progress_text}<div class=\"meter-track\"><div class=\"meter-fill\" data-missing=\"{missing}\" style=\"width:{progress:.2}%;background:var(--cyan)\"></div></div><span class=\"worker-note\">{} · {}s old</span></div>",esc(&label.to_uppercase()),esc(&txt(&checkpoint["task"])),esc(&count(&checkpoint["next"])),esc(&count(&checkpoint["end"])),fresh,esc(&txt(&status["age_seconds"])))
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
    format!("<div class=\"worker-note\"><span class=\"status-badge inline-badge badge-candidate\">Unverified Screening</span> OEIS A085053 · {} bounded screen · k ≤ {depth}. Candidate screening only; full predicate not verified.</div>",esc(&engine.to_uppercase()))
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

    #[test]
    fn dead_man_peer_alert_triggers_strictly_above_300_seconds() {
        let boundary = json!({
            "ts": 1000,
            "peers": {
                "edge-ok": {"online": false, "stale": true, "age_seconds": 300.0},
                "healthy": {"online": true, "stale": false, "age_seconds": 12.0}
            }
        });
        let summary_ok = summarize_status(&boundary);
        assert!(summary_ok.dead_man_peers.is_empty());
        assert_eq!(summary_ok.stale_peers.len(), 1);
        let banner_ok = dead_man_banner_html(&summary_ok);
        assert!(banner_ok.contains("hidden"));
        assert!(!banner_ok.contains("DEAD-MAN PEER ALERT"));
        let html_ok = render(&boundary, "all");
        assert!(html_ok.contains("id=\"deadManBanner\" role=\"alert\" aria-live=\"assertive\" hidden"));
        assert!(!html_ok.contains("<span class=\"dead-man-title\">"));

        let silent = json!({
            "ts": 2000,
            "peers": {
                "jacob-asrock-z690mitx": {"online": false, "stale": true, "age_seconds": 301.0},
                "dormant-box": {"online": false, "stale": true, "last_seen": 1500.0},
                "healthy": {"online": true, "stale": false, "age_seconds": 8.0}
            }
        });
        let summary_alert = summarize_status(&silent);
        assert_eq!(summary_alert.dead_man_peers.len(), 2);
        assert_eq!(summary_alert.dead_man_peers[0].peer, "dormant-box");
        assert_eq!(summary_alert.dead_man_peers[1].peer, "jacob-asrock-z690mitx");
        let html_alert = render(&silent, "all");
        assert!(html_alert.contains("<span class=\"dead-man-title\">⚠ DEAD-MAN PEER ALERT"));
        assert!(html_alert.contains("jacob-asrock-z690mitx"));
        assert!(html_alert.contains("dormant-box"));
        assert!(html_alert.contains("badge-deadman"));
    }

    #[test]
    fn renders_four_distinct_status_badges_responsive_css_themes_and_noscript_fallback() {
        let data = json!({
            "ts": 1000,
            "iroh_ok": true,
            "hits_count": 7,
            "total_receipts": 42,
            "recent_receipts": [
                {"id": "mo-123", "ts": 990, "seq": "42"}
            ],
            "linux214": {
                "host": "onnig",
                "rust_workers": {
                    "cpu": {"task": "oeis-a085053", "start": 0, "end": 1000, "next": 250}
                },
                "rust_worker_status": {
                    "cpu": {"active": true, "stale": false, "age_seconds": 4.0}
                }
            },
            "mac_worker": {
                "gpu": {"active": true, "progress": {"next": 50}}
            },
            "peers": {
                "jacob-asrock-z690mitx": {
                    "online": true, "stale": false, "age_seconds": 10.0,
                    "lease_stale": false, "lease_rate_per_second": 120.5
                },
                "offline-peer": {
                    "online": false, "stale": true, "age_seconds": 420.0
                }
            },
            "public_protocol": {
                "public_pending_verifications": 3
            }
        });
        let html = render(&data, "all");
        // Four visual badges with exact counts:
        // Active cursor workers: linux cpu (1) + mac gpu (1) + jacob (1) = 3
        assert!(html.contains("data-category=\"active-workers\""));
        assert!(html.contains("<strong id=\"badgeActiveWorkersCount\">3</strong> Active Workers advancing cursors"));
        assert!(html.contains("data-category=\"stale-peers\""));
        assert!(html.contains("<strong id=\"badgeStalePeersCount\">1</strong> Stale / Offline Peers"));
        assert!(html.contains("data-category=\"unverified-candidates\""));
        assert!(html.contains("<strong id=\"badgeCandidatesCount\">10</strong> Unverified Screening Candidates"));
        assert!(html.contains("data-category=\"verified-receipts\""));
        assert!(html.contains("<strong id=\"badgeReceiptsCount\">42</strong> Verified Left to Solve Receipts"));

        // Mobile-responsive CSS & light/dark theme support
        assert!(html.contains("@media (max-width: 768px)"));
        assert!(html.contains("@media (prefers-color-scheme: light)"));
        assert!(html.contains("@media (prefers-color-scheme: dark)"));

        // Live SSE with graceful <noscript> fallback
        assert!(html.contains("<noscript><meta http-equiv=\"refresh\" content=\"30\" /></noscript>"));
        assert!(html.contains("new EventSource(\"/api/events\")"));

        // Paused mode disables both <noscript> refresh and EventSource script
        let paused = render_with_refresh(&data, "all", false);
        assert!(!paused.contains("http-equiv=\"refresh\""));
        assert!(!paused.contains("new EventSource(\"/api/events\")"));
    }

    #[test]
    fn status_json_serializes_badges_and_dead_man_alert_cleanly() {
        let data = json!({
            "ts": 5000,
            "iroh_ok": true,
            "iroh_rtt_ms": 2.4,
            "iroh_version": "2.1",
            "hits_count": 4,
            "leases_issued": 11,
            "total_receipts": 19,
            "v2_summary": {"liquid_pts": 12345, "roots": 99},
            "fleet": {"online": 2, "expected": 3, "missing": 1, "machines": {}},
            "peers": {
                "stale-worker": {"online": false, "stale": true, "age_seconds": 360.0, "status": "stale"},
                "active-worker": {"online": true, "stale": false, "age_seconds": 5.0, "lease_stale": false, "status": "computing"}
            },
            "public_protocol": {
                "public_nodes_online": 2,
                "public_nodes_registered": 5,
                "public_queue_depth": 14,
                "public_pending_verifications": 2,
                "ledger_length": 8,
                "ledger_head_sha256": "abcdef0123456789"
            }
        });
        let status = status_json(&data);
        let serialized = serde_json::to_string(&status).expect("valid JSON");
        let parsed: Value = serde_json::from_str(&serialized).expect("round-trip JSON");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["iroh_rtt_ms"], 2.4);
        assert_eq!(parsed["dead_man_threshold_seconds"], 300);
        assert_eq!(parsed["dead_man_alert"]["active"], true);
        assert_eq!(parsed["dead_man_alert"]["stale_peers"][0]["peer"], "stale-worker");
        assert_eq!(parsed["dead_man_alert"]["stale_peers"][0]["age_seconds"], 360.0);
        assert_eq!(parsed["badges"]["active_workers"], 1);
        assert_eq!(parsed["badges"]["stale_peers"], 1);
        assert_eq!(parsed["badges"]["unverified_screening_candidates"], 6);
        assert_eq!(parsed["badges"]["verified_receipts"], 19);
        assert_eq!(parsed["kpis"]["total_receipts"], 19);
        assert_eq!(parsed["kpis"]["hits_count"], 4);
        assert_eq!(parsed["kpis"]["pending_verifications"], 2);
        assert_eq!(parsed["fleet"]["summary"], "2 of 3 machines online");
    }
}
