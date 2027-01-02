#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod metrics;
mod security;
mod telemetry;

use lafto_protocol::{
    fees::{round4, split_fee, DEFAULT_FEE_BPS, FEE_RECIPIENT_ACCOUNT, FEE_RECIPIENT_HANDLE, MAX_FEE_BPS},
    storage::append_jsonl_synced,
};
use metrics::{HubMetricsSnapshot, Metrics};
use security::{
    check_forbidden_lean, eq, sha, strip_v1_prefix, token, valid_handle, valid_id,
    verify_payout_signature, CorsPolicy, RateLimiter, TokenRing,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, TrySendError},
        Arc, Mutex,
    },
    time::Duration,
};
use telemetry::{home, now, telemetry};
use tiny_http::{Header, Request, Response, Server, StatusCode};

const DEFAULT_HUB_WORKERS: usize = 16;

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_owned()
}
fn n(v: &Value, k: &str, d: i64) -> i64 {
    v[k].as_i64()
        .or_else(|| v[k].as_str().and_then(|x| x.parse().ok()))
        .unwrap_or(d)
}
fn f(v: &Value, k: &str, d: f64) -> f64 {
    v[k].as_f64().unwrap_or(d)
}
fn cut(v: &str, len: usize) -> String {
    v.chars().take(len).collect()
}

// Match Python json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=True).
fn python_json(v: &Value) -> String {
    match v {
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| {
                    let key = serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""));
                    format!("{key}:{}", python_json(v))
                })
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(python_json).collect::<Vec<_>>().join(",")
        ),
        Value::Number(n) if n.is_f64() => {
            if let Some(f) = n.as_f64() {
                if f != 0. && (f.abs() < 0.0001 || f.abs() >= 1e16) {
                    let raw = format!("{f:e}");
                    if let Some((mantissa, exponent)) = raw.split_once('e') {
                        if let Ok(exp) = exponent.parse::<i32>() {
                            return format!(
                                "{}e{}{:#02}",
                                mantissa,
                                if exp < 0 { "-" } else { "+" },
                                exp.abs()
                            );
                        }
                    }
                }
            }
            n.to_string()
        }
        _ => v.to_string(),
    }
}

fn canonical(v: &Value) -> String {
    let raw = python_json(v);
    let mut out = String::new();
    for c in raw.chars() {
        if c as u32 >= 127 {
            let mut b = [0; 2];
            for u in c.encode_utf16(&mut b) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        } else {
            out.push(c)
        }
    }
    out
}

fn persist(p: &Path, v: &str) -> std::io::Result<()> {
    let tmp = p.with_extension(format!("tmp.{}", std::process::id()));
    let mut f = fs::File::create(&tmp)?;
    f.write_all(v.as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, p)?;
    if let Some(parent) = p.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn atomic(p: &Path, v: &str) {
    if let Err(error) = persist(p, v) {
        eprintln!("Unable to save {}: {error}", p.display());
    }
}

fn needs_leading_newline(p: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(p) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return false;
    };
    if len == 0 || file.seek(SeekFrom::End(-1)).is_err() {
        return false;
    }
    let mut last = [0u8; 1];
    file.read_exact(&mut last).is_ok() && last[0] != b'\n'
}

fn append(p: &Path, v: &Value) {
    let line = if needs_leading_newline(p) {
        format!("\n{}", canonical(v))
    } else {
        canonical(v)
    };
    if let Err(error) = append_jsonl_synced(p, &line) {
        eprintln!("Unable to append {}: {error}", p.display());
    }
}

fn lines(p: &Path) -> Vec<Value> {
    fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Optional on-chain / Left-to-Solve payout address for the fee share (never required).
fn fee_recipient() -> Value {
    let payout = env::var("LAFTO_FEE_RECIPIENT_ADDRESS").unwrap_or_default();
    json!({
        "handle": FEE_RECIPIENT_HANDLE,
        "account": FEE_RECIPIENT_ACCOUNT,
        "payout_address": payout
    })
}

struct Hub {
    dir: PathBuf,
    secret_ring: TokenRing,
    economics: Value,
    cursors: Value,
    issued: i64,
    peers: BTreeMap<String, Value>,
    hits: Vec<Value>,
    nodes: BTreeMap<String, Value>,
    pool: Vec<Value>,
    leases: BTreeMap<String, Value>,
    subs: Vec<Value>,
    ledger: Vec<Value>,
    head: String,
    ledger_integrity_ok: bool,
}

impl Hub {
    fn load(fee: u64) -> std::io::Result<Self> {
        let dir = PathBuf::from(
            env::var("IROH_HUB_DATA_DIR")
                .unwrap_or_else(|_| home().join("oma_work").to_string_lossy().into()),
        );
        fs::create_dir_all(&dir)?;
        let secret_path = PathBuf::from(env::var("IROH_COORDINATOR_SECRET_FILE").unwrap_or_else(
            |_| {
                home()
                    .join(".config/leftafewthingsout/coordinator_secret.txt")
                    .to_string_lossy()
                    .into()
            },
        ));
        let mut secret = env::var("IROH_COORDINATOR_SECRET")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if secret.is_empty() {
            secret = fs::read_to_string(&secret_path)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if secret.is_empty() {
                secret = token(32);
                if let Some(p) = secret_path.parent() {
                    fs::create_dir_all(p)?;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&secret_path)?;
                    writeln!(file, "{secret}")?;
                }
                #[cfg(not(unix))]
                {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&secret_path)?;
                    writeln!(file, "{secret}")?;
                }
            }
        }
        let prev_secret = env::var("IROH_COORDINATOR_SECRET_PREV")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let ring = TokenRing::new(secret, prev_secret);
        Ok(Self::load_from_ring(dir, ring, fee))
    }

    /// Everything after the data directory and the coordinator secret are known. Tests call
    /// this directly so they touch neither the environment nor the real data directory.
    #[cfg_attr(not(test), allow(dead_code))]
    fn load_from(dir: PathBuf, secret: String, fee: u64) -> Self {
        Self::load_from_ring(dir, TokenRing::new(secret, None), fee)
    }

    fn load_from_ring(dir: PathBuf, secret_ring: TokenRing, fee: u64) -> Self {
        let saved: Value = serde_json::from_str(
            &fs::read_to_string(dir.join("iroh_work_leases.json")).unwrap_or_default(),
        )
        .unwrap_or(json!({}));
        let mut cursors = json!({
            "oeis-a000215": 60_000_000_001i64,
            "oeis-a085053": 60_000_000_000i64,
            "euler-sextic-f": 30_000
        });
        if let Some(m) = saved["cursors"].as_object() {
            for (k, v) in m {
                cursors[k] = v.clone();
            }
        }
        let nodes = serde_json::from_str(
            &fs::read_to_string(dir.join("public_nodes.json")).unwrap_or_default(),
        )
        .unwrap_or_default();
        let pool = lines(&dir.join("public_problem_queue.jsonl"))
            .into_iter()
            .filter(|v| v["id"].is_string())
            .collect();

        let raw_ledger = fs::read_to_string(dir.join("public_ledger.jsonl")).unwrap_or_default();
        let mut ledger_parse_clean = true;
        let mut ledger = Vec::new();
        for line in raw_ledger.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(v) if v["entry_hash"].is_string() => ledger.push(v),
                _ => ledger_parse_clean = false,
            }
        }
        let head = ledger
            .last()
            .map(|v| s(v, "entry_hash"))
            .unwrap_or_else(|| "0".repeat(64));

        let mut subs: Vec<Value> = vec![];
        for v in lines(&dir.join("public_submissions.jsonl")) {
            if v["submission_id"].is_string() {
                if let Some(i) = subs
                    .iter()
                    .position(|x| x["submission_id"] == v["submission_id"])
                {
                    subs[i] = v;
                } else {
                    subs.push(v);
                }
            }
        }
        // The ledger is authoritative after a settlement commit. Rebuild the
        // submission cache after a crash between the two durable file updates.
        for event in &ledger {
            if event["event"] != "proof_settled" {
                continue;
            }
            let payload = &event["payload"];
            let pos = subs
                .iter()
                .position(|v| v["submission_id"] == payload["submission_id"]);
            let idx = if let Some(i) = pos {
                i
            } else {
                subs.push(payload.clone());
                subs.len() - 1
            };
            let sub = &mut subs[idx];
            for key in [
                "status",
                "gross_points",
                "protocol_fee_bps",
                "protocol_fee_points",
                "net_contributor_credit",
                "lts_receipt_seq",
                "fee_recipient",
                "feedback",
            ] {
                if let Some(value) = payload.get(key) {
                    sub[key] = value.clone();
                }
            }
            sub["settled_at"] = payload.get("settled_at").unwrap_or(&event["ts"]).clone();
        }
        let hits = lines(&dir.join("iroh_cluster_hits.jsonl"));
        let ts_now = now();
        let mut leases: BTreeMap<String, Value> = serde_json::from_str(
            &fs::read_to_string(dir.join("public_leases.json")).unwrap_or_default(),
        )
        .unwrap_or_default();
        leases.retain(|_, v| n(v, "expires_at", 0) > ts_now);

        let mut hub = Self {
            dir,
            secret_ring,
            economics: json!({
                "epoch": "genesis-v1",
                "current_fee_bps": fee.min(MAX_FEE_BPS),
                "steady_fee_bps": DEFAULT_FEE_BPS,
                "planned_steady_fee_bps": DEFAULT_FEE_BPS,
                "fee_denomination": "liquid_points_credit",
                "fee_recipient": fee_recipient(),
                "settlement_model": "sha256-hash-chained-proof-of-useful-math",
                "coordinator_handle": FEE_RECIPIENT_HANDLE
            }),
            cursors,
            issued: n(&saved, "leases_issued", 0),
            nodes,
            pool,
            ledger,
            head,
            subs,
            peers: BTreeMap::new(),
            hits,
            leases,
            ledger_integrity_ok: true,
        };
        let integrity = hub.integrity();
        hub.ledger_integrity_ok =
            ledger_parse_clean && integrity["valid"].as_bool().unwrap_or(false);
        if !hub.ledger_integrity_ok {
            eprintln!(
                "WARNING: ledger hash-chain integrity check failed at startup (parse_clean={ledger_parse_clean}): {integrity}"
            );
        }
        hub
    }

    fn save_nodes(&self) {
        match serde_json::to_string(&self.nodes) {
            Ok(encoded) => atomic(&self.dir.join("public_nodes.json"), &encoded),
            Err(error) => eprintln!("Unable to serialize public_nodes.json: {error}"),
        }
    }

    fn save_leases(&self) -> std::io::Result<()> {
        let encoded = serde_json::to_string(&self.leases)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        persist(&self.dir.join("public_leases.json"), &encoded)
    }

    fn save_ledger_checkpoint(&self) {
        let checkpoint = json!({
            "ts": now(),
            "ledger_length": self.ledger.len(),
            "ledger_head_sha256": self.head,
            "integrity": self.integrity(),
            "coordinator": self.coordinator_totals(),
        });
        match serde_json::to_string_pretty(&checkpoint) {
            Ok(encoded) => atomic(&self.dir.join("public_ledger_checkpoint.json"), &encoded),
            Err(error) => eprintln!("Unable to serialize public_ledger_checkpoint.json: {error}"),
        }
    }

    fn event(&mut self, event: &str, payload: Value) -> Value {
        let mut v = json!({
            "index": self.ledger.len(),
            "ts": now(),
            "event": event,
            "prev_hash": self.head,
            "payload": payload
        });
        self.head = sha(&canonical(&v));
        v["entry_hash"] = json!(self.head);
        append(&self.dir.join("public_ledger.jsonl"), &v);
        self.ledger.push(v.clone());
        v
    }

    fn persist_records(&self, name: &str, records: &[Value]) -> std::io::Result<()> {
        let body: String = records.iter().map(|v| format!("{}\n", canonical(v))).collect();
        persist(&self.dir.join(name), &body)
    }

    /// Atomically replace the authoritative ledger before updating submission state.
    /// A directory-fsync error can happen after rename; adopt that on-disk event
    /// in memory, but return an error so only a subsequent durable retry succeeds.
    fn settlement_event(&mut self, payload: Value) -> std::io::Result<Value> {
        let mut event = json!({
            "index": self.ledger.len(),
            "ts": now(),
            "event": "proof_settled",
            "prev_hash": self.head,
            "payload": payload
        });
        event["entry_hash"] = json!(sha(&canonical(&event)));
        let mut next = self.ledger.clone();
        next.push(event.clone());
        let result = self.persist_records("public_ledger.jsonl", &next);
        if result.is_ok() || lines(&self.dir.join("public_ledger.jsonl")) == next {
            self.head = s(&event, "entry_hash");
            self.ledger = next;
        }
        result.map(|()| event)
    }

    fn integrity(&self) -> Value {
        let mut prev = "0".repeat(64);
        for (i, e) in self.ledger.iter().enumerate() {
            let body = json!({
                "index": e["index"],
                "ts": e["ts"],
                "event": e["event"],
                "prev_hash": e["prev_hash"],
                "payload": e["payload"]
            });
            let expected = sha(&canonical(&body));
            if e["index"] != json!(i) || e["prev_hash"] != prev || e["entry_hash"] != expected {
                return json!({"valid": false, "broken_at": i, "length": self.ledger.len()});
            }
            prev = expected;
        }
        json!({"valid": true, "length": self.ledger.len(), "head_hash": prev})
    }

    /// One entry per submission: its latest `proof_settled` event, in ledger order. Sums over
    /// raw events would credit a submission once per copy — and hubs before the idempotent
    /// `/public/settle` appended the event again on every replay.
    fn settled_events(&self) -> Vec<&Value> {
        let mut latest: BTreeMap<String, usize> = BTreeMap::new();
        for (i, e) in self.ledger.iter().enumerate() {
            if e["event"] == "proof_settled" {
                latest.insert(s(&e["payload"], "submission_id"), i);
            }
        }
        let mut indices: Vec<usize> = latest.into_values().collect();
        indices.sort_unstable();
        indices.into_iter().map(|i| &self.ledger[i]).collect()
    }

    fn leaderboard(&self) -> Vec<Value> {
        let mut rows: BTreeMap<String, Value> = BTreeMap::new();
        for e in self.settled_events() {
            let p = &e["payload"];
            if p["status"] != "verified_submitted" {
                continue;
            }
            let handle = s(p, "handle");
            let r = rows.entry(handle.clone()).or_insert(json!({
                "handle": handle,
                "payout_address": p["payout_address"],
                "verified_proofs": 0,
                "gross_liquid_points": 0.0,
                "protocol_fee_points": 0.0,
                "net_contributor_credit": 0.0,
                "last_receipt_seq": null
            }));
            r["verified_proofs"] = json!(n(r, "verified_proofs", 0) + 1);
            for (dst, src) in [
                ("gross_liquid_points", "gross_points"),
                ("protocol_fee_points", "protocol_fee_points"),
                ("net_contributor_credit", "net_contributor_credit"),
            ] {
                r[dst] = json!(round4(f(r, dst, 0.) + f(p, src, 0.)));
            }
            if !p["lts_receipt_seq"].is_null() {
                r["last_receipt_seq"] = p["lts_receipt_seq"].clone();
            }
            if !s(p, "payout_address").is_empty() {
                r["payout_address"] = p["payout_address"].clone();
            }
        }
        let mut out: Vec<_> = rows.into_values().collect();
        out.sort_by(|a, b| {
            f(b, "net_contributor_credit", 0.)
                .total_cmp(&f(a, "net_contributor_credit", 0.))
                .then(n(b, "verified_proofs", 0).cmp(&n(a, "verified_proofs", 0)))
                .then(s(a, "handle").cmp(&s(b, "handle")))
        });
        out
    }

    /// Fee share accrued to the coordinator account from every verified settlement.
    fn coordinator_totals(&self) -> Value {
        let (mut proofs, mut fee_pts) = (0i64, 0f64);
        for e in self.settled_events() {
            let p = &e["payload"];
            if p["status"] == "verified_submitted" {
                proofs += 1;
                fee_pts += f(p, "protocol_fee_points", 0.);
            }
        }
        let mut v = fee_recipient();
        v["verified_proofs"] = json!(proofs);
        v["protocol_fee_points"] = json!(round4(fee_pts));
        v
    }

    fn metrics_snapshot(&self) -> HubMetricsSnapshot {
        let ts_now = now();
        let peers_online = self
            .peers
            .values()
            .filter(|v| ts_now - n(v, "last_seen", 0) <= 300)
            .count();
        let peers_stale = self.peers.len().saturating_sub(peers_online);
        let public_nodes_online = self
            .nodes
            .values()
            .filter(|v| ts_now - n(v, "last_seen", 0) <= 900)
            .count();
        let public_leases_active = self
            .leases
            .values()
            .filter(|v| n(v, "expires_at", 0) > ts_now)
            .count();
        let pending_verifications = self
            .subs
            .iter()
            .filter(|s| s["status"] == "queued_for_verify")
            .count();
        let coord = self.coordinator_totals();
        HubMetricsSnapshot {
            peers_online,
            peers_stale,
            public_nodes_registered: self.nodes.len(),
            public_nodes_online,
            public_queue_depth: self.pool.len(),
            public_leases_active,
            pending_verifications,
            ledger_length: self.ledger.len(),
            ledger_integrity_ok: self.ledger_integrity_ok,
            leases_issued: self.issued,
            hits_count: self.hits.len(),
            protocol_fee_bps: n(&self.economics, "current_fee_bps", DEFAULT_FEE_BPS as i64),
            verified_proofs: n(&coord, "verified_proofs", 0),
            protocol_fee_points: f(&coord, "protocol_fee_points", 0.0),
        }
    }

    fn render_metrics(&self, metrics: &Metrics) -> String {
        metrics.render(&self.metrics_snapshot())
    }

    fn auth(&mut self, d: &Value, bearer: &str) -> Option<Value> {
        let id = s(d, "node_id").trim().to_owned();
        let token = s(d, "node_token");
        let t = if token.trim().is_empty() {
            bearer.strip_prefix("Bearer ").unwrap_or("").trim()
        } else {
            token.trim()
        };
        if t.is_empty() {
            return None;
        }
        let node = self.nodes.get_mut(&id)?;
        if !eq(&s(node, "token_hash"), &sha(t)) {
            return None;
        }
        node["last_seen"] = json!(now());
        Some(node.clone())
    }

    fn handle(
        &mut self,
        method: &str,
        uri: &str,
        mut d: Value,
        secret: &str,
        bearer: &str,
    ) -> (u16, Value) {
        let err = |code, msg: &str| (code, json!({"error": msg}));
        let Ok(url) = url::Url::parse(&format!("http://localhost{uri}")) else {
            return err(400, "invalid_request_uri");
        };
        let path = strip_v1_prefix(url.path());
        let qs: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        let auth = self.secret_ring.verify(secret.trim());

        if method == "GET" {
            let now_ts = now();
            let live: BTreeMap<_, _> = self
                .peers
                .iter()
                .filter(|(_, v)| now_ts - n(v, "last_seen", 0) <= 300)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let stale_peers: Vec<Value> = self
                .peers
                .iter()
                .filter_map(|(name, v)| {
                    let last_seen = n(v, "last_seen", 0);
                    let age = (now_ts - last_seen).max(0);
                    (age > 300).then(|| {
                        json!({
                            "peer": name,
                            "age_seconds": age,
                            "last_seen": last_seen
                        })
                    })
                })
                .collect();
            let pub_live: Vec<_> = self
                .nodes
                .values()
                .filter(|v| now_ts - n(v, "last_seen", 0) <= 900)
                .map(|v| {
                    let mut r = v.clone();
                    if let Some(obj) = r.as_object_mut() {
                        obj.remove("token_hash");
                        obj.remove("registered_at");
                    }
                    r
                })
                .collect();
            return match path {
                "/health" => (
                    200,
                    json!({
                        "ok": true,
                        "version": "3.1",
                        "transport": "iroh-quic-dumbpipe",
                        "security_boundary": "Zero-credential worker hub; public nodes bring their own LLM/compute and NEVER touch coordinator API keys or SSH submission keys.",
                        "credit_note": "Shared coordinator submissions credit @faddat on Left to Solve while the SHA-256 hash-chained Proof-of-Useful-Math ledger tracks exact per-contributor credit.",
                        "hub": telemetry(),
                        "peers": live,
                        "peers_online": live.len(),
                        "stale_peers": stale_peers,
                        "stale_peers_pruned": stale_peers.len(),
                        "public_nodes": pub_live,
                        "public_nodes_online": pub_live.len(),
                        "public_nodes_registered": self.nodes.len(),
                        "public_queue_depth": self.pool.len(),
                        "public_pending_verifications": self.subs.iter().filter(|s| s["status"] == "queued_for_verify").count(),
                        "protocol_economics": self.economics,
                        "ledger_length": self.ledger.len(),
                        "ledger_head_sha256": self.head,
                        "ledger_integrity_ok": self.ledger_integrity_ok,
                        "cursors": self.cursors,
                        "leases_issued": self.issued,
                        "hits_count": self.hits.len()
                    }),
                ),
                "/hits" => (200, json!({"hits": self.hits})),
                "/public/info" => (
                    200,
                    json!({
                        "ok": true,
                        "protocol": "leftafewthingsout-public-node-v1",
                        "tier_model": {
                            "public_node": "Bring your own LLM/CPU/GPU. Lease 26x-ROI pre-screened problems from us, prove locally with your own LLM, submit via our Lean 4.33.1 verification & sole-signer relay."
                        },
                        "lasting_advantage": [
                            "0-token HTTP-HEAD 404-verified fresh compact open roots (no stale or escrowed traps)",
                            "Atomic disjoint problem leasing (zero wasted tokens on duplicate collisions)",
                            "Zero-setup Lean 4.33.1 + Mathlib remote verification & API relay",
                            "SHA-256 hash-chained Proof-of-Useful-Math credit receipts bound to your handle/pubkey"
                        ],
                        "economics": self.economics,
                        "public_nodes_online": pub_live.len(),
                        "public_nodes_registered": self.nodes.len(),
                        "public_queue_depth": self.pool.len(),
                        "ledger_length": self.ledger.len(),
                        "ledger_head_sha256": self.head,
                        "top_contributors": self.leaderboard().into_iter().take(10).collect::<Vec<_>>()
                    }),
                ),
                "/public/leaderboard" => (
                    200,
                    json!({
                        "ok": true,
                        "economics": self.economics,
                        "coordinator": self.coordinator_totals(),
                        "ledger_length": self.ledger.len(),
                        "ledger_head_sha256": self.head,
                        "leaderboard": self.leaderboard()
                    }),
                ),
                "/public/ledger" => {
                    let limit = qs
                        .get("limit")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(50)
                        .clamp(1, 500);
                    let mut v = json!({
                        "ok": true,
                        "ledger_length": self.ledger.len(),
                        "ledger_head_sha256": self.head,
                        "entries": self.ledger[self.ledger.len().saturating_sub(limit)..]
                    });
                    if qs
                        .get("verify")
                        .is_some_and(|x| ["1", "true", "yes"].contains(&x.as_str()))
                    {
                        v["integrity"] = self.integrity();
                    }
                    (200, v)
                }
                "/public/submissions" => {
                    let code = qs
                        .get("include_code")
                        .is_some_and(|x| ["1", "true"].contains(&x.as_str()));
                    if code && !auth {
                        return err(403, "coordinator_secret_required_for_code");
                    }
                    let filter = qs.get("status").map(|x| x.trim()).unwrap_or("");
                    let mut subs: Vec<_> = self
                        .subs
                        .iter()
                        .filter(|s| filter.is_empty() || s["status"] == filter)
                        .cloned()
                        .collect();
                    if subs.len() > 100 {
                        subs.drain(..subs.len() - 100);
                    }
                    if !code {
                        for s in &mut subs {
                            if let Some(obj) = s.as_object_mut() {
                                obj.remove("lean_code");
                            }
                        }
                    }
                    (
                        200,
                        json!({"ok": true, "count": subs.len(), "submissions": subs}),
                    )
                }
                _ if path.starts_with("/public/node/") => {
                    let id = path.trim_start_matches("/public/node/").trim();
                    let Some(node) = self.nodes.get(id) else {
                        return err(404, "public_node_not_found");
                    };
                    let mut r = node.clone();
                    if let Some(obj) = r.as_object_mut() {
                        for k in ["token_hash", "registered_at", "tier", "capabilities"] {
                            obj.remove(k);
                        }
                    }
                    let subs: Vec<_> = self
                        .subs
                        .iter()
                        .filter(|v| v["node_id"] == id)
                        .map(|v| {
                            let mut out = json!({});
                            for k in [
                                "submission_id",
                                "problem_id",
                                "status",
                                "submitted_at",
                                "settled_at",
                                "gross_points",
                                "protocol_fee_points",
                                "net_contributor_credit",
                                "lts_receipt_seq",
                            ] {
                                out[k] = v[k].clone();
                            }
                            out["feedback"] = json!(s(v, "feedback"));
                            out
                        })
                        .collect();
                    (
                        200,
                        json!({"ok": true, "node": r, "submissions": subs[subs.len().saturating_sub(30)..]}),
                    )
                }
                _ => err(404, "not_found"),
            };
        }
        if method != "POST" {
            return err(405, "method_not_allowed");
        }
        match path {
            "/heartbeat" => {
                let peer = cut(d["peer"].as_str().unwrap_or("unknown"), 64);
                d["last_seen"] = json!(now());
                if d["tier"].is_null() {
                    d["tier"] = json!("private");
                }
                self.peers.insert(peer.clone(), d);
                (
                    200,
                    json!({
                        "ok": true,
                        "peer": peer,
                        "peers_online": self.peers.values().filter(|v| now() - n(v, "last_seen", 0) <= 300).count()
                    }),
                )
            }
            "/work/lease" => {
                let task = d["task"].as_str().unwrap_or("oeis-a085053");
                if self.cursors[task].is_null() {
                    return err(400, &format!("unknown_task:{task}"));
                }
                let span = n(&d, "span", 10_000_000).clamp(1000, 500_000_000);
                let mut start = n(&self.cursors, task, 0);
                if task == "oeis-a000215" {
                    start |= 1;
                }
                let end = start + span * if task == "oeis-a000215" { 2 } else { 1 };
                let prev_cursor = self.cursors[task].clone();
                let prev_issued = self.issued;
                self.cursors[task] = json!(end);
                self.issued += 1;
                if let Err(error) = persist(
                    &self.dir.join("iroh_work_leases.json"),
                    &json!({"cursors": self.cursors, "leases_issued": self.issued}).to_string(),
                ) {
                    self.cursors[task] = prev_cursor;
                    self.issued = prev_issued;
                    eprintln!("Lease persistence failure: {error}");
                    return err(503, "lease_storage_unavailable");
                }
                (
                    200,
                    json!({
                        "ok": true,
                        "lease_id": self.issued,
                        "peer": cut(d["peer"].as_str().unwrap_or("unknown"), 64),
                        "task": task,
                        "start": start,
                        "end": end,
                        "span": span
                    }),
                )
            }
            "/hit" => {
                d["received_at"] = json!(now());
                append(&self.dir.join("iroh_cluster_hits.jsonl"), &d);
                self.hits.push(d);
                (200, json!({"ok": true, "recorded": self.hits.len()}))
            }
            "/public/register" => {
                let handle = s(&d, "handle").trim().to_owned();
                if !valid_handle(&handle) {
                    return err(400, "invalid_handle_use_alphanumeric_2_to_48_chars");
                }
                let payout = cut(s(&d, "payout_address").trim(), 128);
                let payout_sig_raw = s(&d, "payout_signature").trim().to_owned();
                let payout_verification = if payout_sig_raw.is_empty() {
                    None
                } else {
                    match verify_payout_signature(&handle, &payout, &payout_sig_raw) {
                        Ok(ver) => Some(ver),
                        Err(code) => return err(400, code),
                    }
                };
                let payout_verified = payout_verification.as_ref().is_some_and(|v| v.verified);
                let provider = cut(d["llm_provider"].as_str().unwrap_or("byo-llm").trim(), 64);
                let caps = d["capabilities"]
                    .as_array()
                    .cloned()
                    .unwrap_or(vec![json!("byo-llm")])
                    .iter()
                    .take(12)
                    .map(|v| json!(cut(v.as_str().unwrap_or(""), 32)))
                    .collect::<Vec<_>>();
                let id = format!("pub_{}", token(6));
                let raw = format!("lafto_{}", token(20));
                let mut node_rec = json!({
                    "node_id": id,
                    "handle": handle,
                    "payout_address": payout,
                    "payout_verified": payout_verified,
                    "tier": "public",
                    "llm_provider": provider,
                    "capabilities": caps,
                    "token_hash": sha(&raw),
                    "registered_at": now(),
                    "last_seen": now(),
                    "leases_count": 0,
                    "submissions_count": 0
                });
                let mut event_payload = json!({
                    "node_id": id,
                    "handle": handle,
                    "payout_address": payout,
                    "payout_verified": payout_verified,
                    "llm_provider": provider
                });
                if let Some(ver) = &payout_verification {
                    node_rec["payout_signature_scheme"] = json!(ver.scheme);
                    node_rec["payout_signature_sha256"] = json!(ver.signature_sha256);
                    event_payload["payout_signature_scheme"] = json!(ver.scheme);
                    event_payload["payout_signature_sha256"] = json!(ver.signature_sha256);
                }
                self.nodes.insert(id.clone(), node_rec);
                self.save_nodes();
                let e = self.event("public_node_registered", event_payload);
                let mut resp = json!({
                    "ok": true,
                    "node_id": id,
                    "node_token": raw,
                    "tier": "public",
                    "handle": handle,
                    "payout_address": payout,
                    "payout_verified": payout_verified,
                    "economics": self.economics,
                    "ledger_index": e["index"],
                    "entry_hash": e["entry_hash"],
                    "notice": "Save your node_token locally. Bring your own LLM/compute; proofs are verified in Lean 4 & relayed via our coordinator with hash-chained Proof-of-Useful-Math receipts."
                });
                if let Some(ver) = &payout_verification {
                    resp["payout_signature_scheme"] = json!(ver.scheme);
                }
                (200, resp)
            }
            "/public/lease" => {
                let Some(node) = self.auth(&d, bearer) else {
                    return err(401, "invalid_or_missing_public_node_token");
                };
                let ttl = n(&d, "ttl_sec", 900).clamp(120, 3600);
                let ts = now();
                self.leases.retain(|_, v| n(v, "expires_at", 0) > ts);
                let used: HashSet<_> = self
                    .subs
                    .iter()
                    .filter(|v| {
                        v["status"] == "queued_for_verify" || v["status"] == "verified_submitted"
                    })
                    .map(|v| s(v, "problem_id"))
                    .collect();
                let item = self
                    .pool
                    .iter()
                    .find(|v| {
                        !s(v, "id").is_empty()
                            && !used.contains(&s(v, "id"))
                            && !self.leases.contains_key(&s(v, "id"))
                    })
                    .cloned();
                let Some(item) = item else {
                    return (
                        200,
                        json!({
                            "ok": false,
                            "error": "no_unleased_problems_available",
                            "hint": "Coordinator refills the 404-verified fresh root queue every 15 minutes; retry shortly or request /work/lease for 0-token numerical compute."
                        }),
                    );
                };
                let item_id = s(&item, "id");
                self.leases.insert(
                    item_id.clone(),
                    json!({
                        "node_id": node["node_id"],
                        "handle": node["handle"],
                        "leased_at": ts,
                        "expires_at": ts + ttl
                    }),
                );
                if let Err(error) = self.save_leases() {
                    self.leases.remove(&item_id);
                    eprintln!("Public lease persistence failure: {error}");
                    return err(503, "lease_storage_unavailable");
                }
                if let Some(rec) = self.nodes.get_mut(&s(&node, "node_id")) {
                    rec["leases_count"] = json!(n(rec, "leases_count", 0) + 1);
                }
                self.save_nodes();
                (
                    200,
                    json!({
                        "ok": true,
                        "node_id": node["node_id"],
                        "handle": node["handle"],
                        "problem": item,
                        "statement_raw_url": format!("https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/{}.lean", s(&item, "id")),
                        "expires_at": ts + ttl,
                        "ttl_sec": ttl,
                        "economics": self.economics
                    }),
                )
            }
            "/public/submit" => {
                let Some(node) = self.auth(&d, bearer) else {
                    return err(401, "invalid_or_missing_public_node_token");
                };
                let pid = s(&d, "problem_id").trim().to_owned();
                let code = s(&d, "lean_code");
                let error = if !valid_id(&pid) {
                    Some("invalid_problem_id")
                } else if code.trim().chars().count() < 16 {
                    Some("empty_or_too_short_lean_code")
                } else if code.len() > 262144 {
                    Some("lean_code_exceeds_256kib")
                } else {
                    check_forbidden_lean(&code)
                };
                if let Some(e) = error {
                    return (400, json!({"ok": false, "error": e}));
                }
                let hash = sha(&code);
                if let Some(v) = self
                    .subs
                    .iter()
                    .find(|v| v["problem_id"] == pid && v["proof_sha256"] == hash)
                {
                    return (
                        409,
                        json!({
                            "ok": false,
                            "error": "duplicate_proof_already_submitted",
                            "existing_submission_id": v["submission_id"]
                        }),
                    );
                }
                let pts = self
                    .pool
                    .iter()
                    .find(|v| v["id"] == pid)
                    .map(|v| n(v, "liquid_points", 46))
                    .unwrap_or(46);
                let id = format!("sub_{}", token(8));
                let fee = self.economics["current_fee_bps"].clone();
                let sub = json!({
                    "submission_id": id,
                    "node_id": node["node_id"],
                    "handle": node["handle"],
                    "payout_address": node["payout_address"],
                    "problem_id": pid,
                    "repo_path": format!("proofs/{pid}.lean"),
                    "proof_sha256": hash,
                    "llm_model": cut(d["llm_model"].as_str().unwrap_or(node["llm_provider"].as_str().unwrap_or("byo-llm")), 64),
                    "estimated_liquid_points": pts,
                    "protocol_fee_bps": fee,
                    "status": "queued_for_verify",
                    "submitted_at": now(),
                    "lean_code": code
                });
                append(&self.dir.join("public_submissions.jsonl"), &sub);
                self.subs.push(sub);
                if let Some(rec) = self.nodes.get_mut(&s(&node, "node_id")) {
                    rec["submissions_count"] = json!(n(rec, "submissions_count", 0) + 1);
                }
                self.save_nodes();
                let e = self.event(
                    "proof_submitted",
                    json!({
                        "submission_id": id,
                        "node_id": node["node_id"],
                        "handle": node["handle"],
                        "payout_address": node["payout_address"],
                        "problem_id": pid,
                        "proof_sha256": hash,
                        "protocol_fee_bps": fee
                    }),
                );
                (
                    200,
                    json!({
                        "ok": true,
                        "submission_id": id,
                        "problem_id": pid,
                        "proof_sha256": hash,
                        "status": "queued_for_verify",
                        "protocol_fee_bps": fee,
                        "estimated_liquid_points": pts,
                        "ledger_index": e["index"],
                        "entry_hash": e["entry_hash"]
                    }),
                )
            }
            "/public/settle" => {
                if !auth {
                    return err(403, "coordinator_secret_required");
                }
                let id = s(&d, "submission_id").trim().to_owned();
                let status = s(&d, "status").trim().to_owned();
                if !["verified_submitted", "rejected"].contains(&status.as_str()) {
                    return err(400, "invalid_settlement_status");
                }
                let Some(sub_index) = self.subs.iter().position(|v| v["submission_id"] == id)
                else {
                    return err(404, "submission_not_found");
                };
                let mut sub = self.subs[sub_index].clone();
                // Include a commit adopted after a rename/directory-sync error.
                let existing = self
                    .ledger
                    .iter()
                    .rev()
                    .find(|e| e["event"] == "proof_settled" && e["payload"]["submission_id"] == id)
                    .cloned();
                if let Some(event) = &existing {
                    if let Some(obj) = event["payload"].as_object() {
                        for (key, value) in obj {
                            sub[key] = value.clone();
                        }
                    }
                    sub["settled_at"] = event["payload"]
                        .get("settled_at")
                        .unwrap_or(&event["ts"])
                        .clone();
                }
                let gross_raw = if status == "verified_submitted" {
                    f(&d, "liquid_points", f(&sub, "estimated_liquid_points", 0.))
                } else {
                    0.
                };
                let fee_bps_raw = n(
                    &d,
                    "protocol_fee_bps",
                    n(
                        &sub,
                        "protocol_fee_bps",
                        n(&self.economics, "current_fee_bps", DEFAULT_FEE_BPS as i64),
                    ),
                );
                let split = split_fee(gross_raw, fee_bps_raw.max(0) as u64);
                let gross = split.gross_points;
                let fee = split.fee_bps as i64;
                let fee_pts = split.fee_points;
                let net = split.net_contributor_credit;
                // A settlement is final. The same request again (a retry after a lost answer)
                // is answered from the ledger; anything else for a settled submission is a
                // conflict. Neither may append a second `proof_settled` event, which would
                // credit the contributor and the coordinator fee a second time.
                if !sub["settled_at"].is_null() {
                    let recorded = json!({
                        "status": sub["status"],
                        "settled_at": sub["settled_at"],
                        "gross_points": sub["gross_points"],
                        "protocol_fee_bps": sub["protocol_fee_bps"],
                        "protocol_fee_points": sub["protocol_fee_points"],
                        "net_contributor_credit": sub["net_contributor_credit"],
                        "lts_receipt_seq": sub["lts_receipt_seq"]
                    });
                    let same = sub["status"] == json!(status)
                        && f(&sub, "gross_points", 0.) == gross
                        && n(&sub, "protocol_fee_bps", 0) == fee
                        && f(&sub, "protocol_fee_points", 0.) == fee_pts
                        && f(&sub, "net_contributor_credit", 0.) == net
                        && sub["lts_receipt_seq"] == d["lts_receipt_seq"];
                    if !same {
                        return (
                            409,
                            json!({
                                "ok": false,
                                "error": "submission_already_settled",
                                "recorded": recorded
                            }),
                        );
                    }
                    // A legacy submission-only write is recoverable below. Never
                    // acknowledge an idempotent replay without a durable ledger event.
                    if let Some(event) = &existing {
                        self.subs[sub_index] = sub.clone();
                        if self.persist_records("public_ledger.jsonl", &self.ledger).is_err()
                            || self.persist_records("public_submissions.jsonl", &self.subs).is_err()
                        {
                            return err(503, "settlement_storage_unavailable");
                        }
                        self.save_ledger_checkpoint();
                        return (
                            200,
                            json!({
                                "ok": true,
                                "submission_id": id,
                                "status": status,
                                "gross_points": gross,
                                "protocol_fee_bps": fee,
                                "protocol_fee_points": fee_pts,
                                "net_contributor_credit": net,
                                "fee_recipient": sub["fee_recipient"],
                                "ledger_index": event["index"],
                                "entry_hash": event["entry_hash"],
                                "idempotent_replay": true
                            }),
                        );
                    }
                }
                let was_settled = !sub["settled_at"].is_null();
                sub["status"] = json!(status);
                if !was_settled {
                    sub["settled_at"] = json!(now());
                }
                sub["gross_points"] = json!(gross);
                sub["protocol_fee_bps"] = json!(fee);
                sub["protocol_fee_points"] = json!(fee_pts);
                sub["net_contributor_credit"] = json!(net);
                if sub["fee_recipient"].is_null() {
                    sub["fee_recipient"] = fee_recipient();
                }
                sub["lts_receipt_seq"] = d["lts_receipt_seq"].clone();
                sub["feedback"] = json!(cut(&s(&d, "feedback"), 2000));
                let mut payload = json!({});
                for k in [
                    "submission_id",
                    "node_id",
                    "handle",
                    "payout_address",
                    "problem_id",
                    "proof_sha256",
                    "status",
                    "lts_receipt_seq",
                    "gross_points",
                    "protocol_fee_bps",
                    "protocol_fee_points",
                    "net_contributor_credit",
                    "fee_recipient",
                    "settled_at",
                    "feedback",
                ] {
                    payload[k] = sub[k].clone();
                }
                let e = match self.settlement_event(payload) {
                    Ok(event) => event,
                    Err(_) => return err(503, "settlement_storage_unavailable"),
                };
                self.subs[sub_index] = sub.clone();
                if status == "rejected" {
                    self.leases.remove(&s(&sub, "problem_id"));
                }
                self.save_ledger_checkpoint();
                if self
                    .persist_records("public_submissions.jsonl", &self.subs)
                    .is_err()
                {
                    return err(503, "settlement_storage_unavailable");
                }
                (
                    200,
                    json!({
                        "ok": true,
                        "submission_id": id,
                        "status": status,
                        "gross_points": gross,
                        "protocol_fee_bps": fee,
                        "protocol_fee_points": fee_pts,
                        "net_contributor_credit": net,
                        "fee_recipient": sub["fee_recipient"],
                        "ledger_index": e["index"],
                        "entry_hash": e["entry_hash"]
                    }),
                )
            }
            "/public/queue/sync" => {
                if !auth {
                    return err(403, "coordinator_secret_required");
                }
                let empty = vec![];
                let items = if d.get("problems").is_none() {
                    &empty
                } else if let Some(a) = d["problems"].as_array() {
                    a
                } else {
                    return err(400, "problems_must_be_list");
                };
                let mut seen = HashSet::new();
                self.pool = items
                    .iter()
                    .filter_map(|v| {
                        let id = s(v, "id").trim().to_owned();
                        if !valid_id(&id) || !seen.insert(id.clone()) {
                            return None;
                        }
                        Some(json!({
                            "id": id,
                            "liquid_points": n(v, "liquid_points", 46),
                            "code_lines": n(v, "code_lines", 0),
                            "commit_date": s(v, "commit_date")
                        }))
                    })
                    .collect();
                atomic(
                    &self.dir.join("public_problem_queue.jsonl"),
                    &self
                        .pool
                        .iter()
                        .map(|v| format!("{}\n", canonical(v)))
                        .collect::<String>(),
                );
                (200, json!({"ok": true, "synced": self.pool.len()}))
            }
            _ => err(404, "not_found"),
        }
    }
}

struct ServerState {
    hub: Mutex<Hub>,
    metrics: Metrics,
    rate_limiter: RateLimiter,
    cors: CorsPolicy,
}

enum ResponseBody {
    Json(Value),
    Text {
        content_type: &'static str,
        body: String,
    },
}

struct HttpResponse {
    status: u16,
    body: ResponseBody,
    allowed_origin: Option<String>,
}

struct HttpRequest<'a> {
    method: &'a str,
    uri: &'a str,
    body_bytes: Option<&'a [u8]>,
    origin: Option<&'a str>,
    secret: &'a str,
    bearer: &'a str,
    remote_ip: &'a str,
}

impl ServerState {
    fn dispatch(&self, req: HttpRequest<'_>) -> HttpResponse {
        let allowed_origin = self.cors.allowed_origin(req.origin).map(str::to_owned);
        if req.method == "OPTIONS" {
            return HttpResponse {
                status: 204,
                body: ResponseBody::Json(Value::Null),
                allowed_origin,
            };
        }

        let parsed_path = url::Url::parse(&format!("http://localhost{}", req.uri))
            .ok()
            .map(|u| u.path().to_owned());
        let normalized_path = parsed_path.as_deref().map(strip_v1_prefix).unwrap_or("");

        if req.method == "GET" && normalized_path == "/metrics" {
            let body = {
                let hub = self.hub.lock().unwrap_or_else(|e| e.into_inner());
                hub.render_metrics(&self.metrics)
            };
            self.metrics.record_response(200);
            return HttpResponse {
                status: 200,
                body: ResponseBody::Text {
                    content_type: "text/plain; version=0.0.4; charset=utf-8",
                    body,
                },
                allowed_origin,
            };
        }

        let mut d = json!({});
        if req.method == "POST" {
            let bytes = req.body_bytes.unwrap_or(&[]);
            if bytes.len() > 2_000_000 {
                self.metrics.record_response(413);
                return HttpResponse {
                    status: 413,
                    body: ResponseBody::Json(json!({"error": "request_body_too_large"})),
                    allowed_origin,
                };
            }
            match serde_json::from_slice::<Value>(bytes) {
                Ok(v) if v.is_object() => d = v,
                _ => {
                    self.metrics.record_response(400);
                    return HttpResponse {
                        status: 400,
                        body: ResponseBody::Json(json!({"error": "invalid_json"})),
                        allowed_origin,
                    };
                }
            }
        }

        if RateLimiter::is_rate_limited_route(req.method, normalized_path) {
            let token_hint = req
                .bearer
                .strip_prefix("Bearer ")
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .or_else(|| d["node_token"].as_str().map(str::trim).filter(|t| !t.is_empty()))
                .or_else(|| d["node_id"].as_str().map(str::trim).filter(|t| !t.is_empty()));
            if !self.rate_limiter.allow_request(req.remote_ip, token_hint) {
                self.metrics.record_rate_limited();
                self.metrics.record_response(429);
                return HttpResponse {
                    status: 429,
                    body: ResponseBody::Json(json!({"error": "rate_limit_exceeded"})),
                    allowed_origin,
                };
            }
        }

        let (code, value) = self
            .hub
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .handle(req.method, req.uri, d, req.secret, req.bearer);
        self.metrics.record_response(code);
        HttpResponse {
            status: code,
            body: ResponseBody::Json(value),
            allowed_origin,
        }
    }
}

fn add_cors_headers<R: Read>(response: &mut Response<R>, allowed_origin: Option<&str>) {
    if let Some(origin) = allowed_origin {
        if let Ok(h) = Header::from_bytes("Access-Control-Allow-Origin", origin) {
            response.add_header(h);
        }
    }
    for (k, v) in [
        ("Vary", "Origin"),
        ("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
        (
            "Access-Control-Allow-Headers",
            "Content-Type, Authorization, X-Coordinator-Secret",
        ),
    ] {
        if let Ok(h) = Header::from_bytes(k, v) {
            response.add_header(h);
        }
    }
}

fn build_response(resp: HttpResponse) -> Response<std::io::Cursor<Vec<u8>>> {
    let (content_type, body) = match resp.body {
        ResponseBody::Json(value) => {
            let text = if resp.status == 204 {
                String::new()
            } else {
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned())
            };
            ("application/json", text)
        }
        ResponseBody::Text { content_type, body } => (content_type, body),
    };
    let mut response = Response::from_string(body).with_status_code(StatusCode(resp.status));
    if let Ok(h) = Header::from_bytes("Content-Type", content_type) {
        response.add_header(h);
    }
    add_cors_headers(&mut response, resp.allowed_origin.as_deref());
    response
}

fn respond_json(req: Request, code: u16, value: Value, allowed_origin: Option<&str>) {
    let response = build_response(HttpResponse {
        status: code,
        body: ResponseBody::Json(value),
        allowed_origin: allowed_origin.map(str::to_owned),
    });
    let _ = req.respond(response);
}

fn request_header(req: &Request, key: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(key))
        .map(|h| h.value.as_str().to_owned())
}

fn serve(mut req: Request, state: &ServerState) {
    let origin_hdr = request_header(&req, "Origin");
    let method = req.method().as_str().to_owned();
    let uri = req.url().to_owned();
    let secret = request_header(&req, "X-Coordinator-Secret").unwrap_or_default();
    let bearer = request_header(&req, "Authorization").unwrap_or_default();
    let remote_ip = req
        .remote_addr()
        .map(|addr| addr.ip().to_string())
        .unwrap_or_default();

    let body_bytes = if method == "POST" {
        let mut body = Vec::new();
        if req
            .as_reader()
            .take(2_000_001)
            .read_to_end(&mut body)
            .is_err()
        {
            let allowed_origin = state.cors.allowed_origin(origin_hdr.as_deref());
            state.metrics.record_response(413);
            respond_json(
                req,
                413,
                json!({"error": "request_body_too_large"}),
                allowed_origin,
            );
            return;
        }
        Some(body)
    } else {
        None
    };

    let resp = state.dispatch(HttpRequest {
        method: &method,
        uri: &uri,
        body_bytes: body_bytes.as_deref(),
        origin: origin_hdr.as_deref(),
        secret: &secret,
        bearer: &bearer,
        remote_ip: &remote_ip,
    });
    let _ = req.respond(build_response(resp));
}

fn configured_workers() -> usize {
    env::var("LTS_HUB_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_HUB_WORKERS)
        .clamp(1, 256)
}

#[cfg(unix)]
extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_signal_handlers() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_shutdown_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

fn main() {
    let mut bind = "127.0.0.1".to_owned();
    let mut port = 7420u16;
    let mut fee = DEFAULT_FEE_BPS;
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--bind" => match args.next() {
                Some(v) => bind = v,
                None => {
                    eprintln!("missing value for --bind");
                    std::process::exit(2);
                }
            },
            "--port" => match args.next().and_then(|v| v.parse::<u16>().ok()) {
                Some(v) => port = v,
                None => {
                    eprintln!("invalid value for --port");
                    std::process::exit(2);
                }
            },
            "--fee-bps" => match args.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(v) => fee = v,
                None => {
                    eprintln!("invalid value for --fee-bps");
                    std::process::exit(2);
                }
            },
            "-h" | "--help" => {
                println!(
                    "iroh-cluster-hub [--bind 127.0.0.1] [--port 7420] [--fee-bps {DEFAULT_FEE_BPS}]  (default: 10% of verified points to {FEE_RECIPIENT_HANDLE})"
                );
                return;
            }
            _ => {
                eprintln!("unknown option: {a}");
                std::process::exit(2);
            }
        }
    }

    let hub = match Hub::load(fee) {
        Ok(h) => h,
        Err(error) => {
            eprintln!("failed to initialize hub state: {error}");
            std::process::exit(1);
        }
    };
    let workers = configured_workers();
    let queue_capacity = (workers * 4).max(64);
    let server = match Server::http(format!("{bind}:{port}")) {
        Ok(s) => Arc::new(s),
        Err(error) => {
            eprintln!("failed to bind {bind}:{port}: {error}");
            std::process::exit(1);
        }
    };

    install_signal_handlers();

    println!(
        "IROH_CLUSTER_HUB_V3_LISTENING | {bind}:{port} | fee_bps={} | queue={} | ledger={} | workers={} | ledger_integrity_ok={}",
        hub.economics["current_fee_bps"],
        hub.pool.len(),
        hub.ledger.len(),
        workers,
        hub.ledger_integrity_ok
    );

    let state = Arc::new(ServerState {
        hub: Mutex::new(hub),
        metrics: Metrics::new(),
        rate_limiter: RateLimiter::from_env(),
        cors: CorsPolicy::from_env(),
    });

    let (tx, rx) = mpsc::sync_channel::<Request>(queue_capacity);
    let shared_rx = Arc::new(Mutex::new(rx));
    let mut handles = Vec::with_capacity(workers);
    for idx in 0..workers {
        let worker_rx = Arc::clone(&shared_rx);
        let worker_state = Arc::clone(&state);
        if let Ok(handle) = std::thread::Builder::new()
            .name(format!("hub-worker-{idx}"))
            .spawn(move || loop {
                let next = {
                    let guard = worker_rx.lock().unwrap_or_else(|e| e.into_inner());
                    guard.recv()
                };
                match next {
                    Ok(req) => serve(req, &worker_state),
                    Err(_) => break,
                }
            })
        {
            handles.push(handle);
        }
    }

    let watcher_done = Arc::new(AtomicBool::new(false));
    let watcher_done_flag = Arc::clone(&watcher_done);
    let watcher_server = Arc::clone(&server);
    let watcher = std::thread::Builder::new()
        .name("hub-shutdown-watcher".into())
        .spawn(move || {
            while !watcher_done_flag.load(Ordering::Relaxed) {
                if SHUTDOWN.load(Ordering::SeqCst) {
                    watcher_server.unblock();
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
        .ok();

    for req in server.incoming_requests() {
        if SHUTDOWN.load(Ordering::SeqCst) {
            let origin_hdr = request_header(&req, "Origin");
            let allowed_origin = state.cors.allowed_origin(origin_hdr.as_deref());
            state.metrics.record_response(503);
            respond_json(
                req,
                503,
                json!({"error": "hub_shutting_down"}),
                allowed_origin,
            );
            break;
        }
        match tx.try_send(req) {
            Ok(()) => {}
            Err(TrySendError::Full(req)) => {
                let origin_hdr = request_header(&req, "Origin");
                let allowed_origin = state.cors.allowed_origin(origin_hdr.as_deref());
                state.metrics.record_queue_overloaded();
                state.metrics.record_response(503);
                respond_json(
                    req,
                    503,
                    json!({"error": "hub_worker_pool_saturated"}),
                    allowed_origin,
                );
            }
            Err(TrySendError::Disconnected(_)) => break,
        }
    }

    watcher_done.store(true, Ordering::SeqCst);
    drop(tx);
    for handle in handles {
        let _ = handle.join();
    }
    if let Some(w) = watcher {
        let _ = w.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::payout_binding_message;
    use crate::telemetry::{
        add_gpu_percent, gpu_usage, hostname, load_averages, merge_gpu_counters,
        parse_intel_fdinfo, GpuCounter,
    };
    use std::time::Instant;

    #[test]
    fn host_telemetry_preserves_missing_load_samples() {
        assert!(!hostname().is_empty());
        let loads = load_averages();
        assert!(loads.len() <= 3);
        #[cfg(windows)]
        assert!(loads.is_empty());
    }

    /// A hub with its own empty data directory and a known coordinator secret.
    fn test_hub(tag: &str) -> Hub {
        let dir = std::env::temp_dir().join(format!(
            "iroh-cluster-hub-test-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Hub::load_from(dir, "test-secret".into(), DEFAULT_FEE_BPS)
    }

    /// Register a node, lease `prob-1` from the coordinator's queue and submit a proof; the id.
    fn submitted(hub: &mut Hub) -> String {
        let reg = hub.handle("POST", "/public/register", json!({"handle": "tester"}), "", "");
        assert_eq!(reg.0, 200, "{reg:?}");
        let creds = json!({"node_id": s(&reg.1, "node_id"), "node_token": s(&reg.1, "node_token")});
        let sync = hub.handle(
            "POST",
            "/public/queue/sync",
            json!({"problems": [{"id": "prob-1", "liquid_points": 46}]}),
            "test-secret",
            "",
        );
        assert_eq!(sync.0, 200, "{sync:?}");
        let lease = hub.handle("POST", "/public/lease", creds.clone(), "", "");
        assert_eq!(lease.1["problem"]["id"], json!("prob-1"), "{lease:?}");
        let mut body = creds.clone();
        for (k, v) in [
            ("problem_id", json!("prob-1")),
            ("llm_model", json!("m")),
            ("lean_code", json!("theorem t : True := by trivial")),
        ] {
            body[k] = v;
        }
        let sub = hub.handle("POST", "/public/submit", body, "", "");
        assert_eq!(sub.0, 200, "{sub:?}");
        s(&sub.1, "submission_id")
    }

    fn settle_body(id: &str, points: f64, receipt: i64) -> Value {
        json!({"submission_id": id, "status": "verified_submitted", "liquid_points": points, "lts_receipt_seq": receipt})
    }

    #[test]
    fn settling_the_same_submission_twice_credits_it_once() {
        let mut hub = test_hub("replay");
        let id = submitted(&mut hub);
        let first = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46.0, 7),
            "test-secret",
            "",
        );
        assert_eq!(first.0, 200, "{first:?}");
        assert_eq!(first.1["protocol_fee_points"], json!(4.6));
        // A retried request after a lost answer is answered from the ledger, not credited again.
        let replay = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46.0, 7),
            "test-secret",
            "",
        );
        assert_eq!(replay.0, 200, "{replay:?}");
        assert_eq!(replay.1["idempotent_replay"], json!(true));
        assert_eq!(replay.1["ledger_index"], first.1["ledger_index"]);
        assert_eq!(replay.1["entry_hash"], first.1["entry_hash"]);
        // Anything else for a settled submission is a conflict that changes nothing.
        for other in [
            settle_body(&id, 50.0, 7),
            settle_body(&id, 46.0, 8),
            json!({"submission_id": id, "status": "rejected"}),
        ] {
            let conflict = hub.handle("POST", "/public/settle", other, "test-secret", "");
            assert_eq!(conflict.0, 409, "{conflict:?}");
            assert_eq!(conflict.1["error"], json!("submission_already_settled"));
            assert_eq!(conflict.1["recorded"]["protocol_fee_points"], json!(4.6));
        }

        let events: Vec<_> = hub
            .ledger
            .iter()
            .filter(|e| e["event"] == "proof_settled")
            .collect();
        assert_eq!(events.len(), 1, "exactly one ledger event per settlement");
        let coordinator = hub.coordinator_totals();
        assert_eq!(
            (
                coordinator["verified_proofs"].clone(),
                coordinator["protocol_fee_points"].clone()
            ),
            (json!(1), json!(4.6))
        );
        let rows = hub.leaderboard();
        assert_eq!(
            (
                rows[0]["verified_proofs"].clone(),
                rows[0]["net_contributor_credit"].clone()
            ),
            (json!(1), json!(41.4))
        );
        assert_eq!(hub.integrity()["valid"], json!(true));
        // Still the coordinator's secret that settles.
        assert_eq!(
            hub.handle("POST", "/public/settle", settle_body(&id, 46.0, 7), "", "")
                .0,
            403
        );
    }

    /// Ledgers written before `/public/settle` was idempotent may hold the same settlement more
    /// than once. Sums count each submission once (its latest event), so those stop
    /// double-crediting without rewriting history.
    #[test]
    fn aggregates_count_each_submission_once_even_when_the_ledger_repeats_it() {
        let mut hub = test_hub("legacy");
        let event = |id: &str| {
            json!({
                "submission_id": id,
                "node_id": "pub_1",
                "handle": "tester",
                "payout_address": "",
                "problem_id": "prob-1",
                "proof_sha256": "x",
                "status": "verified_submitted",
                "lts_receipt_seq": 1,
                "gross_points": 46.0,
                "protocol_fee_bps": 1000,
                "protocol_fee_points": 4.6,
                "net_contributor_credit": 41.4,
                "fee_recipient": fee_recipient()
            })
        };
        hub.event("proof_settled", event("sub_a"));
        hub.event("proof_settled", event("sub_a"));
        hub.event("proof_settled", event("sub_b"));
        hub.event("proof_settled", event("sub_b"));
        hub.event("proof_settled", event("sub_b"));
        let coordinator = hub.coordinator_totals();
        assert_eq!(
            (
                coordinator["verified_proofs"].clone(),
                coordinator["protocol_fee_points"].clone()
            ),
            (json!(2), json!(9.2))
        );
        let rows = hub.leaderboard();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0]["verified_proofs"].clone(),
                rows[0]["net_contributor_credit"].clone()
            ),
            (json!(2), json!(82.8))
        );
        assert_eq!(hub.settled_events().len(), 2);
    }

    fn restart(hub: &Hub) -> Hub {
        Hub::load_from(hub.dir.clone(), "test-secret".into(), DEFAULT_FEE_BPS)
    }

    #[test]
    fn settlement_survives_restart_and_preserves_recorded_recipient() {
        let mut hub = test_hub("restart");
        let id = submitted(&mut hub);
        let first = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46., 7),
            "test-secret",
            "",
        );
        assert_eq!(first.0, 200);
        let mut loaded = restart(&hub);
        let replay = loaded.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46., 7),
            "test-secret",
            "",
        );
        assert_eq!(replay.0, 200);
        assert_eq!(replay.1["entry_hash"], first.1["entry_hash"]);
        assert_eq!(replay.1["fee_recipient"], first.1["fee_recipient"]);
        assert_eq!(loaded.settled_events().len(), 1);
        assert_eq!(loaded.integrity()["valid"], true);
    }

    #[test]
    fn failed_ledger_write_never_marks_submission_settled() {
        let mut hub = test_hub("ledger-failure");
        let id = submitted(&mut hub);
        let ledger_before = hub.ledger.clone();
        // Force the atomic write's temporary-file open to fail, preserving ledger.
        let blocked = hub
            .dir
            .join(format!("public_ledger.tmp.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let failed = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46., 7),
            "test-secret",
            "",
        );
        assert_eq!(failed.0, 503);
        assert_eq!(hub.ledger, ledger_before);
        assert!(hub.subs[0]["settled_at"].is_null());
        let mut loaded = restart(&hub);
        assert!(loaded.subs[0]["settled_at"].is_null());
        fs::remove_dir(&blocked).unwrap();
        assert_eq!(
            loaded
                .handle(
                    "POST",
                    "/public/settle",
                    settle_body(&id, 46., 7),
                    "test-secret",
                    ""
                )
                .0,
            200
        );
        assert_eq!(loaded.settled_events().len(), 1);
    }

    #[test]
    fn ledger_commit_recovers_after_submission_write_failure_and_restart() {
        let mut hub = test_hub("cache-failure");
        let id = submitted(&mut hub);
        let blocked = hub
            .dir
            .join(format!("public_submissions.tmp.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let failed = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46., 7),
            "test-secret",
            "",
        );
        assert_eq!(failed.0, 503);
        assert_eq!(hub.settled_events().len(), 1);
        assert_eq!(
            lines(&hub.dir.join("public_submissions.jsonl"))[0]["status"],
            "queued_for_verify"
        );
        // Simulates process death after the durable ledger, before its cache.
        let mut loaded = restart(&hub);
        assert_eq!(loaded.subs[0]["status"], "verified_submitted");
        assert_eq!(
            loaded
                .handle(
                    "POST",
                    "/public/settle",
                    settle_body(&id, 46., 7),
                    "test-secret",
                    ""
                )
                .0,
            503
        );
        fs::remove_dir(&blocked).unwrap();
        let replay = loaded.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46., 7),
            "test-secret",
            "",
        );
        assert_eq!(replay.0, 200);
        assert_eq!(replay.1["idempotent_replay"], true);
        assert_eq!(loaded.settled_events().len(), 1);
        assert_eq!(
            restart(&loaded).coordinator_totals()["protocol_fee_points"],
            json!(4.6)
        );
        assert_eq!(loaded.integrity()["valid"], true);
    }

    #[test]
    fn legacy_submission_only_settlement_can_repair_missing_ledger() {
        let mut hub = test_hub("legacy-interrupted");
        let id = submitted(&mut hub);
        let before = hub.ledger.clone();
        assert_eq!(
            hub.handle(
                "POST",
                "/public/settle",
                settle_body(&id, 46., 7),
                "test-secret",
                ""
            )
            .0,
            200
        );
        // Older hubs wrote the submission first. Model that interrupted state.
        hub.persist_records("public_ledger.jsonl", &before).unwrap();
        let mut loaded = restart(&hub);
        assert!(!loaded.subs[0]["settled_at"].is_null());
        assert_eq!(loaded.settled_events().len(), 0);
        let repaired = loaded.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46., 7),
            "test-secret",
            "",
        );
        assert_eq!(repaired.0, 200);
        assert!(repaired.1["entry_hash"].is_string());
        assert!(repaired.1["ledger_index"].is_u64());
        assert_eq!(restart(&loaded).settled_events().len(), 1);
        assert_eq!(loaded.integrity()["valid"], true);
    }

    fn gpu_fixture(driver: &str, counters: &str, owner: &str) -> BTreeMap<String, GpuCounter> {
        parse_intel_fdinfo(
            &format!("drm-driver: {driver}\ndrm-pdev: 0000:00:02.0\ndrm-client-id: 9\n{counters}"),
            owner,
        )
    }

    #[test]
    fn intel_gpu_time_counters_deduplicate_shared_fds_and_processes() {
        let fixture = "drm-engine-render: 100000000 ns\ndrm-engine-capacity-render: 1\n";
        let mut before = gpu_fixture("i915", fixture, "10:100");
        merge_gpu_counters(&mut before, gpu_fixture("i915", fixture, "10:100"));
        merge_gpu_counters(&mut before, gpu_fixture("i915", fixture, "11:200"));
        assert_eq!(before.len(), 1);
        let after = fixture.replace("100000000", "600000000");
        let mut current = gpu_fixture("i915", &after, "10:100");
        merge_gpu_counters(&mut current, gpu_fixture("i915", &after, "11:200"));
        let usage = gpu_usage(&mut current, &before, 1., 2).unwrap();
        assert_eq!(usage["percent"], 50.);
        assert_eq!(usage["process_count"], 2);
        // PID reuse or a changed shared-owner set requires a new baseline.
        let mut replaced = gpu_fixture("i915", &after, "10:300");
        assert!(gpu_usage(&mut replaced, &before, 1., 1).is_none());
    }

    #[test]
    fn intel_xe_cycles_use_gpu_clock_and_engine_capacity() {
        let old = "drm-cycles-compute: 100\ndrm-total-cycles-compute: 1000\ndrm-engine-capacity-compute: 2\n";
        let new = "drm-cycles-compute: 400\ndrm-total-cycles-compute: 1200\ndrm-engine-capacity-compute: 2\n";
        let before = gpu_fixture("xe", old, "10:100");
        let mut current = gpu_fixture("xe", new, "10:100");
        let usage = gpu_usage(&mut current, &before, 12., 1).unwrap();
        assert_eq!(usage["engine_percent"]["compute"], 150.);
        assert_eq!(usage["busiest_engine_percent"], 75.);
        let mut telemetry = json!({"gpu_process": usage});
        add_gpu_percent(&mut telemetry, &[]);
        assert_eq!(telemetry["gpu_pct"], 75.);
        assert_eq!(telemetry["gpu_pct_source"], "proc_fdinfo_lts_gpu");
        add_gpu_percent(&mut telemetry, &[42.]);
        assert_eq!(telemetry["gpu_pct"], 42.);
        assert_eq!(telemetry["gpu_pct_source"], "sysfs_gpu_busy_percent");
    }

    #[test]
    fn intel_gpu_counter_regression_retains_high_water_mark() {
        let before = gpu_fixture("i915", "drm-engine-render: 1000 ms", "10:100");
        let mut regressed = gpu_fixture("i915", "drm-engine-render: 800 ms", "10:100");
        assert_eq!(
            gpu_usage(&mut regressed, &before, 1., 1).unwrap()["percent"],
            0.
        );
        assert_eq!(regressed.values().next().unwrap().busy, 1_000_000_000);
        let mut recovered = gpu_fixture("i915", "drm-engine-render: 1100 ms", "10:100");
        assert_eq!(
            gpu_usage(&mut recovered, &regressed, 1., 1).unwrap()["percent"],
            10.
        );
        let before = gpu_fixture(
            "xe",
            "drm-cycles-render: 100\ndrm-total-cycles-render: 1000",
            "10:100",
        );
        let mut regressed = gpu_fixture(
            "xe",
            "drm-cycles-render: 80\ndrm-total-cycles-render: 900",
            "10:100",
        );
        assert!(gpu_usage(&mut regressed, &before, 1., 1).is_none());
        assert_eq!(regressed.values().next().unwrap().total, Some(1000));
    }

    #[test]
    fn intel_gpu_missing_or_invalid_samples_do_not_fabricate_utilization() {
        for fields in [
            "drm-cycles-render: 100",
            "drm-engine-render: 20 ns\ndrm-engine-capacity-render: 0",
            "drm-engine-render: 100 bananas",
            "drm-engine-render: 18446744073709551615 ms",
        ] {
            assert!(gpu_fixture("xe", fields, "10:100").is_empty());
        }
        assert!(gpu_fixture("amdgpu", "drm-engine-render: 10 ns", "10:100").is_empty());
        let mut first = gpu_fixture("i915", "drm-engine-render: 10 ns", "10:100");
        assert!(gpu_usage(&mut first, &BTreeMap::new(), 1., 1).is_none());
        let mut telemetry = json!({});
        add_gpu_percent(&mut telemetry, &[f64::NAN, f64::INFINITY, -1., 101.]);
        assert!(telemetry.get("gpu_pct").is_none());
    }

    #[test]
    fn intel_gpu_time_and_cycle_forms_are_not_double_counted() {
        let both = "drm-engine-render: 100 ns\ndrm-cycles-render: 10\ndrm-total-cycles-render: 100\n";
        let counters = gpu_fixture("xe", both, "10:100");
        assert_eq!(counters.len(), 1);
        assert!(counters.values().next().unwrap().total.is_none());
    }

    #[test]
    fn restart_preserves_public_leases_prunes_expired_and_reloads_hits() {
        let mut hub = test_hub("restart-safe");
        let items = vec![json!({"id": "mo-999001"}), json!({"id": "mo-999002"})];
        hub.persist_records("public_problem_queue.jsonl", &items)
            .unwrap();
        hub.pool = items;
        let (_, reg) = hub.handle("POST", "/public/register", json!({"handle": "alice"}), "", "");
        let nid = s(&reg, "node_id");
        let tok = s(&reg, "node_token");
        let (code, leased) = hub.handle(
            "POST",
            "/public/lease",
            json!({"node_id": &nid, "node_token": &tok, "ttl_sec": 600}),
            "",
            "",
        );
        assert_eq!(code, 200);
        assert_eq!(leased["problem"]["id"], "mo-999001");
        assert_eq!(
            hub.handle("POST", "/hit", json!({"task": "oeis-a085053", "n": 42}), "", "")
                .0,
            200
        );
        // Inject an already-expired lease to verify pruning on restart.
        hub.leases
            .insert("mo-expired".into(), json!({"node_id": "x", "expires_at": 1}));
        hub.save_leases().unwrap();

        let mut loaded = restart(&hub);
        assert!(loaded.leases.contains_key("mo-999001"));
        assert!(!loaded.leases.contains_key("mo-expired"));
        assert_eq!(loaded.hits.len(), 1);
        assert_eq!(loaded.hits[0]["n"], 42);
        // Next lease after restart must not duplicate mo-999001.
        let (code2, leased2) = loaded.handle(
            "POST",
            "/public/lease",
            json!({"node_id": &nid, "node_token": &tok, "ttl_sec": 600}),
            "",
            "",
        );
        assert_eq!(code2, 200);
        assert_eq!(leased2["problem"]["id"], "mo-999002");
    }

    #[test]
    fn work_lease_rolls_back_in_memory_cursor_on_persist_failure() {
        let mut hub = test_hub("work-lease-rollback");
        let orig_cursor = hub.cursors["oeis-a085053"].clone();
        let orig_issued = hub.issued;
        let blocked = hub
            .dir
            .join(format!("iroh_work_leases.tmp.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let (code, _) = hub.handle(
            "POST",
            "/work/lease",
            json!({"task": "oeis-a085053", "span": 1000}),
            "",
            "",
        );
        assert_eq!(code, 503);
        assert_eq!(hub.cursors["oeis-a085053"], orig_cursor);
        assert_eq!(hub.issued, orig_issued);
        fs::remove_dir(&blocked).unwrap();
    }

    #[test]
    fn v1_prefix_routes_match_unversioned_routes() {
        assert_eq!(strip_v1_prefix("/v1/health"), "/health");
        assert_eq!(strip_v1_prefix("/v1/public/info"), "/public/info");
        assert_eq!(strip_v1_prefix("/v1/metrics"), "/metrics");
        assert_eq!(strip_v1_prefix("/v10/health"), "/v10/health");
        assert_eq!(strip_v1_prefix("/health"), "/health");

        let mut hub = test_hub("v1-routes");
        let (code_h, health) = hub.handle("GET", "/v1/health", json!({}), "", "");
        assert_eq!(code_h, 200);
        assert_eq!(health["ok"], json!(true));
        assert_eq!(health["ledger_integrity_ok"], json!(true));

        let (code_i, info) = hub.handle("GET", "/v1/public/info", json!({}), "", "");
        assert_eq!(code_i, 200);
        assert_eq!(info["ok"], json!(true));

        let (code_r, reg) = hub.handle(
            "POST",
            "/v1/public/register",
            json!({"handle": "v1user"}),
            "",
            "",
        );
        assert_eq!(code_r, 200);
        let nid = s(&reg, "node_id");
        let (code_n, node) = hub.handle("GET", &format!("/v1/public/node/{nid}"), json!({}), "", "");
        assert_eq!(code_n, 200);
        assert_eq!(node["node"]["handle"], json!("v1user"));
    }

    #[test]
    fn prometheus_metrics_exposition_includes_hub_counters_and_gauges() {
        let mut hub = test_hub("metrics");
        let id = submitted(&mut hub);
        let _ = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46.0, 11),
            "test-secret",
            "",
        );
        let metrics = Metrics::new();
        metrics.record_response(200);
        metrics.record_response(403);
        metrics.record_rate_limited();
        metrics.record_response(429);
        metrics.record_queue_overloaded();
        metrics.record_response(503);

        let text = hub.render_metrics(&metrics);
        assert!(text.contains("# TYPE lafto_hub_up gauge\nlafto_hub_up 1\n"));
        assert!(text.contains("lafto_hub_requests_total 4\n"));
        assert!(text.contains("lafto_hub_rate_limited_total 1\n"));
        assert!(text.contains("lafto_hub_queue_overloaded_total 1\n"));
        assert!(text.contains("lafto_hub_auth_failures_total 1\n"));
        assert!(text.contains("lafto_hub_ledger_integrity_ok 1\n"));
        assert!(text.contains("lafto_hub_verified_proofs_total 1\n"));
        assert!(text.contains("lafto_hub_protocol_fee_bps 1000\n"));
        assert!(text.contains("lafto_hub_protocol_fee_points_total 4.6000\n"));
    }

    #[test]
    fn rate_limiter_enforces_per_ip_and_per_token_sliding_window() {
        assert!(RateLimiter::is_rate_limited_route("POST", "/public/register"));
        assert!(RateLimiter::is_rate_limited_route("POST", "/public/lease"));
        assert!(RateLimiter::is_rate_limited_route("POST", "/public/submit"));
        assert!(!RateLimiter::is_rate_limited_route("GET", "/health"));
        assert!(!RateLimiter::is_rate_limited_route("POST", "/heartbeat"));

        let rl = RateLimiter::new(2);
        let t0 = Instant::now();
        assert!(rl.allow_request_at("10.0.0.1", Some("tok-a"), t0));
        assert!(rl.allow_request_at("10.0.0.1", Some("tok-a"), t0 + Duration::from_secs(10)));
        // Third request within 60s blocked by IP + token.
        assert!(!rl.allow_request_at("10.0.0.1", Some("tok-a"), t0 + Duration::from_secs(20)));
        // Same token from a different IP is still blocked by per-token bucket.
        assert!(!rl.allow_request_at("10.0.0.2", Some("tok-a"), t0 + Duration::from_secs(25)));
        // Different IP + different token is allowed.
        assert!(rl.allow_request_at("10.0.0.2", Some("tok-b"), t0 + Duration::from_secs(25)));
        // After the 60s window passes, the original key is allowed again.
        assert!(rl.allow_request_at("10.0.0.1", Some("tok-a"), t0 + Duration::from_secs(61)));
    }

    #[test]
    fn cors_allowlist_permits_local_tauri_lts_and_configured_origins_only() {
        let policy = CorsPolicy::from_extra_csv(Some("https://lefttosolve.com, *, https://hub.example.org"));
        for allowed in [
            "http://127.0.0.1:7420",
            "http://127.0.0.1",
            "http://localhost:3000",
            "http://localhost",
            "tauri://localhost",
            "https://tauri.localhost",
            "lts://localhost",
            "https://lefttosolve.com",
            "https://hub.example.org",
        ] {
            assert_eq!(
                policy.allowed_origin(Some(allowed)),
                Some(allowed),
                "expected allowed origin: {allowed}"
            );
        }
        for rejected in [
            "*",
            "",
            "https://evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "http://localhost@evil.com",
            "http://localhost:3000/extra",
            "https://localhost:3000",
        ] {
            assert_eq!(
                policy.allowed_origin(Some(rejected)),
                None,
                "expected rejected origin: {rejected}"
            );
        }
    }

    #[test]
    fn token_ring_supports_zero_downtime_secret_rotation() {
        let dir = std::env::temp_dir().join(format!(
            "iroh-cluster-hub-test-{}-token-ring",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let ring = TokenRing::new("new-coord-secret", Some("prev-coord-secret".into()));
        let mut hub = Hub::load_from_ring(dir, ring, DEFAULT_FEE_BPS);

        // Both current and previous coordinator secrets authorize protected endpoints.
        assert_eq!(
            hub.handle(
                "POST",
                "/public/queue/sync",
                json!({"problems": [{"id": "rot-1", "liquid_points": 46}]}),
                "new-coord-secret",
                ""
            )
            .0,
            200
        );
        assert_eq!(
            hub.handle(
                "POST",
                "/public/queue/sync",
                json!({"problems": [{"id": "rot-2", "liquid_points": 46}]}),
                "prev-coord-secret",
                ""
            )
            .0,
            200
        );
        assert_eq!(
            hub.handle(
                "POST",
                "/public/queue/sync",
                json!({"problems": []}),
                "wrong-secret",
                ""
            )
            .0,
            403
        );
    }

    #[test]
    fn startup_integrity_check_detects_tampered_ledger_and_exposes_in_health() {
        let mut hub = test_hub("startup-integrity");
        let _ = submitted(&mut hub);
        assert!(hub.ledger_integrity_ok);
        let (code, health) = hub.handle("GET", "/health", json!({}), "", "");
        assert_eq!(code, 200);
        assert_eq!(health["ledger_integrity_ok"], json!(true));

        // Tamper with a ledger entry on disk without updating its hash chain.
        let ledger_path = hub.dir.join("public_ledger.jsonl");
        let mut entries = lines(&ledger_path);
        entries[0]["payload"]["handle"] = json!("tampered");
        hub.persist_records("public_ledger.jsonl", &entries).unwrap();

        let mut reloaded = restart(&hub);
        assert!(!reloaded.ledger_integrity_ok);
        let (code2, health2) = reloaded.handle("GET", "/health", json!({}), "", "");
        assert_eq!(code2, 200);
        assert_eq!(health2["ledger_integrity_ok"], json!(false));
    }

    #[test]
    fn settlement_writes_checkpoint_and_health_exposes_stale_peers() {
        let mut hub = test_hub("checkpoint-stale");
        let id = submitted(&mut hub);
        let settled = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id, 46.0, 9),
            "test-secret",
            "",
        );
        assert_eq!(settled.0, 200);
        let checkpoint_raw = fs::read_to_string(hub.dir.join("public_ledger_checkpoint.json"))
            .expect("checkpoint file written");
        let checkpoint: Value = serde_json::from_str(&checkpoint_raw).unwrap();
        assert_eq!(checkpoint["ledger_length"], json!(hub.ledger.len()));
        assert_eq!(checkpoint["ledger_head_sha256"], json!(hub.head));
        assert_eq!(checkpoint["integrity"]["valid"], json!(true));
        assert_eq!(checkpoint["coordinator"]["protocol_fee_points"], json!(4.6));

        // Inject one live peer and one stale peer.
        let now_ts = now();
        hub.peers
            .insert("fresh-peer".into(), json!({"peer": "fresh-peer", "last_seen": now_ts - 10}));
        hub.peers
            .insert("old-peer".into(), json!({"peer": "old-peer", "last_seen": now_ts - 600}));
        let (code, health) = hub.handle("GET", "/health", json!({}), "", "");
        assert_eq!(code, 200);
        assert_eq!(health["peers_online"], json!(1));
        assert_eq!(health["stale_peers_pruned"], json!(1));
        let stale = health["stale_peers"].as_array().unwrap();
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0]["peer"], json!("old-peer"));
        assert!(stale[0]["age_seconds"].as_i64().unwrap() >= 600);
    }

    #[test]
    fn register_supports_optional_payout_signature_verification() {
        let mut hub = test_hub("payout-sig");

        // Missing payout_signature succeeds with payout_verified=false.
        let (c0, r0) = hub.handle(
            "POST",
            "/public/register",
            json!({"handle": "nosig", "payout_address": "0xabc"}),
            "",
            "",
        );
        assert_eq!(c0, 200);
        assert_eq!(r0["payout_verified"], json!(false));

        // payout_signature without payout_address is rejected.
        let (c1, r1) = hub.handle(
            "POST",
            "/public/register",
            json!({"handle": "bad1", "payout_signature": "sha256:deadbeef"}),
            "",
            "",
        );
        assert_eq!(c1, 400);
        assert_eq!(r1["error"], json!("payout_address_required_for_payout_signature"));

        // Wrong sha256 binding digest is rejected.
        let (c2, r2) = hub.handle(
            "POST",
            "/public/register",
            json!({
                "handle": "bad2",
                "payout_address": "0x1234",
                "payout_signature": format!("sha256:{}", "a".repeat(64))
            }),
            "",
            "",
        );
        assert_eq!(c2, 400);
        assert_eq!(r2["error"], json!("invalid_payout_signature"));

        // Valid sha256 binding digest verifies and records payout_verified=true.
        let digest = sha(&payout_binding_message("gooduser", "0x1234"));
        let (c3, r3) = hub.handle(
            "POST",
            "/public/register",
            json!({
                "handle": "gooduser",
                "payout_address": "0x1234",
                "payout_signature": format!("sha256:{digest}")
            }),
            "",
            "",
        );
        assert_eq!(c3, 200, "{r3:?}");
        assert_eq!(r3["payout_verified"], json!(true));
        assert_eq!(r3["payout_signature_scheme"], json!("sha256-binding"));
    }

    #[test]
    fn http_dispatch_handles_metrics_v1_cors_and_rate_limit_end_to_end() {
        let state = ServerState {
            hub: Mutex::new(test_hub("http-dispatch")),
            metrics: Metrics::new(),
            rate_limiter: RateLimiter::new(1),
            cors: CorsPolicy::from_extra_csv(None),
        };

        // 1. GET /v1/metrics returns Prometheus text with allowed CORS origin and never `*`.
        let r1 = state.dispatch(HttpRequest {
            method: "GET",
            uri: "/v1/metrics",
            body_bytes: None,
            origin: Some("tauri://localhost"),
            secret: "",
            bearer: "",
            remote_ip: "127.0.0.1",
        });
        assert_eq!(r1.status, 200);
        assert_eq!(r1.allowed_origin.as_deref(), Some("tauri://localhost"));
        let metrics_text = match &r1.body {
            ResponseBody::Text { content_type, body } => {
                assert!(content_type.contains("text/plain"));
                body.clone()
            }
            ResponseBody::Json(_) => panic!("expected text/plain prometheus response"),
        };
        assert!(metrics_text.contains("lafto_hub_up 1"));
        let http1 = build_response(r1);
        let hdrs1: Vec<(String, String)> = http1
            .headers()
            .iter()
            .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
            .collect();
        assert!(hdrs1
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("Access-Control-Allow-Origin") && v == "tauri://localhost"));
        assert!(!hdrs1
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("Access-Control-Allow-Origin") && v == "*"));

        // 2. Disallowed Origin omits Access-Control-Allow-Origin.
        let r2 = state.dispatch(HttpRequest {
            method: "GET",
            uri: "/health",
            body_bytes: None,
            origin: Some("https://evil.example"),
            secret: "",
            bearer: "",
            remote_ip: "127.0.0.1",
        });
        assert_eq!(r2.status, 200);
        assert_eq!(r2.allowed_origin, None);
        let http2 = build_response(r2);
        assert!(!http2
            .headers()
            .iter()
            .any(|h| h.field.as_str().as_str().eq_ignore_ascii_case("Access-Control-Allow-Origin")));

        // 3. Rate limit on POST /v1/public/register: 1st succeeds, 2nd returns 429 rate_limit_exceeded.
        let reg_body = br#"{"handle":"ratetest1"}"#;
        let r3 = state.dispatch(HttpRequest {
            method: "POST",
            uri: "/v1/public/register",
            body_bytes: Some(reg_body),
            origin: Some("http://127.0.0.1:7420"),
            secret: "",
            bearer: "",
            remote_ip: "127.0.0.1",
        });
        assert_eq!(r3.status, 200);

        let r4 = state.dispatch(HttpRequest {
            method: "POST",
            uri: "/v1/public/register",
            body_bytes: Some(reg_body),
            origin: Some("http://127.0.0.1:7420"),
            secret: "",
            bearer: "",
            remote_ip: "127.0.0.1",
        });
        assert_eq!(r4.status, 429);
        match r4.body {
            ResponseBody::Json(val) => assert_eq!(val["error"], json!("rate_limit_exceeded")),
            ResponseBody::Text { .. } => panic!("expected json 429 error"),
        }

        // 4. Subsequent GET /metrics reflects recorded rate_limited_total=1.
        let r5 = state.dispatch(HttpRequest {
            method: "GET",
            uri: "/metrics",
            body_bytes: None,
            origin: None,
            secret: "",
            bearer: "",
            remote_ip: "127.0.0.1",
        });
        assert_eq!(r5.status, 200);
        match r5.body {
            ResponseBody::Text { body, .. } => {
                assert!(body.contains("lafto_hub_rate_limited_total 1\n"));
            }
            ResponseBody::Json(_) => panic!("expected text/plain prometheus response"),
        }
    }

    #[test]
    fn leftover_tmp_files_do_not_corrupt_load_or_break_subsequent_atomic_writes() {
        let mut hub = test_hub("leftover-tmp");
        let id1 = submitted(&mut hub);
        let first = hub.handle(
            "POST",
            "/public/settle",
            settle_body(&id1, 46.0, 101),
            "test-secret",
            "",
        );
        assert_eq!(first.0, 200, "{first:?}");
        let work1 = hub.handle(
            "POST",
            "/work/lease",
            json!({"task": "oeis-a085053", "span": 1000, "peer": "p1"}),
            "",
            "",
        );
        assert_eq!(work1.0, 200, "{work1:?}");

        let pid = std::process::id();
        // Plant leftover partial `.tmp.<pid>` and stale-PID `.tmp.99999` files before restart.
        for name in [
            format!("public_ledger.tmp.{pid}"),
            "public_ledger.tmp.99999".into(),
            format!("public_submissions.tmp.{pid}"),
            format!("public_leases.tmp.{pid}"),
            format!("public_nodes.tmp.{pid}"),
            format!("iroh_work_leases.tmp.{pid}"),
            format!("public_ledger_checkpoint.tmp.{pid}"),
            format!("public_problem_queue.tmp.{pid}"),
        ] {
            fs::write(hub.dir.join(name), b"{\"truncated_crash_garbage\":").unwrap();
        }

        let mut loaded = restart(&hub);
        assert!(loaded.ledger_integrity_ok);
        assert_eq!(loaded.integrity()["valid"], json!(true));
        assert_eq!(loaded.settled_events().len(), 1);
        assert_eq!(loaded.issued, 1);
        assert_eq!(
            loaded.coordinator_totals()["protocol_fee_points"],
            json!(4.6)
        );

        // Subsequent atomic writes across all state files overwrite leftover `.tmp.<pid>` cleanly.
        let reg2 = loaded.handle("POST", "/public/register", json!({"handle": "bob"}), "", "");
        assert_eq!(reg2.0, 200, "{reg2:?}");
        let creds2 = json!({
            "node_id": s(&reg2.1, "node_id"),
            "node_token": s(&reg2.1, "node_token")
        });
        let sync2 = loaded.handle(
            "POST",
            "/public/queue/sync",
            json!({"problems": [{"id": "prob-2", "liquid_points": 46}]}),
            "test-secret",
            "",
        );
        assert_eq!(sync2.0, 200, "{sync2:?}");
        let lease2 = loaded.handle("POST", "/public/lease", creds2.clone(), "", "");
        assert_eq!(lease2.0, 200, "{lease2:?}");
        assert_eq!(lease2.1["problem"]["id"], json!("prob-2"));

        let mut sub_body = creds2;
        sub_body["problem_id"] = json!("prob-2");
        sub_body["llm_model"] = json!("m");
        sub_body["lean_code"] = json!("theorem t2 : 1 + 1 = 2 := by rfl");
        let sub2 = loaded.handle("POST", "/public/submit", sub_body, "", "");
        assert_eq!(sub2.0, 200, "{sub2:?}");
        let id2 = s(&sub2.1, "submission_id");

        let settle2 = loaded.handle(
            "POST",
            "/public/settle",
            settle_body(&id2, 46.0, 102),
            "test-secret",
            "",
        );
        assert_eq!(settle2.0, 200, "{settle2:?}");

        let work2 = loaded.handle(
            "POST",
            "/work/lease",
            json!({"task": "oeis-a085053", "span": 1000, "peer": "p2"}),
            "",
            "",
        );
        assert_eq!(work2.0, 200, "{work2:?}");
        assert_eq!(work2.1["lease_id"], json!(2));

        // Current-PID temp files were atomically renamed onto their target paths.
        for stem in [
            "public_ledger",
            "public_submissions",
            "public_leases",
            "public_nodes",
            "iroh_work_leases",
            "public_ledger_checkpoint",
            "public_problem_queue",
        ] {
            assert!(
                !loaded.dir.join(format!("{stem}.tmp.{pid}")).exists(),
                "expected {stem}.tmp.{pid} to be renamed away"
            );
        }

        let reloaded = restart(&loaded);
        assert!(reloaded.ledger_integrity_ok);
        assert_eq!(reloaded.integrity()["valid"], json!(true));
        assert_eq!(reloaded.settled_events().len(), 2);
        assert_eq!(reloaded.issued, 2);
        assert_eq!(
            reloaded.coordinator_totals()["protocol_fee_points"],
            json!(9.2)
        );
    }

    #[test]
    fn truncated_trailing_jsonl_lines_are_ignored_while_valid_rows_survive_restart() {
        let mut hub = test_hub("truncated-jsonl");
        let id1 = submitted(&mut hub);
        assert_eq!(
            hub.handle("POST", "/hit", json!({"task": "oeis-a085053", "n": 11}), "", "")
                .0,
            200
        );
        assert_eq!(
            hub.handle("POST", "/hit", json!({"task": "oeis-a085053", "n": 22}), "", "")
                .0,
            200
        );

        // Simulate mid-line crash truncation at the tail of both append-only JSONL files.
        let mut sub_file = OpenOptions::new()
            .append(true)
            .open(hub.dir.join("public_submissions.jsonl"))
            .unwrap();
        sub_file
            .write_all(b"{\"submission_id\":\"sub_cut\",\"problem_id\":\"prob-cut\",\"status\":")
            .unwrap();
        sub_file.sync_all().unwrap();

        let mut hit_file = OpenOptions::new()
            .append(true)
            .open(hub.dir.join("iroh_cluster_hits.jsonl"))
            .unwrap();
        hit_file
            .write_all(b"{\"task\":\"oeis-a085053\",\"n\":99")
            .unwrap();
        hit_file.sync_all().unwrap();

        let mut loaded = restart(&hub);
        assert!(loaded.ledger_integrity_ok);
        assert_eq!(loaded.integrity()["valid"], json!(true));
        assert_eq!(loaded.subs.len(), 1);
        assert_eq!(loaded.subs[0]["submission_id"], json!(id1));
        assert_eq!(loaded.hits.len(), 2);
        assert_eq!(loaded.hits[0]["n"], json!(11));
        assert_eq!(loaded.hits[1]["n"], json!(22));

        // Subsequent settlement and hit append still work cleanly after recovery.
        let settled = loaded.handle(
            "POST",
            "/public/settle",
            settle_body(&id1, 46.0, 201),
            "test-secret",
            "",
        );
        assert_eq!(settled.0, 200, "{settled:?}");
        assert_eq!(
            loaded
                .handle("POST", "/hit", json!({"task": "oeis-a085053", "n": 33}), "", "")
                .0,
            200
        );

        let reloaded = restart(&loaded);
        assert!(reloaded.ledger_integrity_ok);
        assert_eq!(reloaded.subs.len(), 1);
        assert_eq!(reloaded.subs[0]["status"], json!("verified_submitted"));
        assert_eq!(reloaded.hits.len(), 3);
        assert_eq!(reloaded.hits[2]["n"], json!(33));
    }

    #[test]
    fn corrupted_or_truncated_lease_files_recover_cleanly_without_panicking() {
        let mut hub = test_hub("corrupt-leases");
        let reg = hub.handle("POST", "/public/register", json!({"handle": "alice"}), "", "");
        assert_eq!(reg.0, 200, "{reg:?}");
        let creds = json!({
            "node_id": s(&reg.1, "node_id"),
            "node_token": s(&reg.1, "node_token")
        });
        assert_eq!(
            hub.handle(
                "POST",
                "/public/queue/sync",
                json!({"problems": [{"id": "prob-recover-1", "liquid_points": 46}]}),
                "test-secret",
                ""
            )
            .0,
            200
        );
        assert_eq!(
            hub.handle("POST", "/public/lease", creds.clone(), "", "").0,
            200
        );
        assert_eq!(
            hub.handle(
                "POST",
                "/work/lease",
                json!({"task": "oeis-a085053", "span": 2000}),
                "",
                ""
            )
            .0,
            200
        );

        // Corrupt both lease files with truncated JSON.
        fs::write(
            hub.dir.join("public_leases.json"),
            b"{\"prob-recover-1\":{\"node_id\":\"pub_1\",\"expires_at\":",
        )
        .unwrap();
        fs::write(
            hub.dir.join("iroh_work_leases.json"),
            b"{\"cursors\":{\"oeis-a085053\":600000",
        )
        .unwrap();

        let loaded = restart(&hub);
        assert!(loaded.ledger_integrity_ok);
        assert!(loaded.leases.is_empty());
        assert_eq!(loaded.issued, 0);
        assert_eq!(loaded.cursors["oeis-a000215"], json!(60_000_000_001i64));
        assert_eq!(loaded.cursors["oeis-a085053"], json!(60_000_000_000i64));
        assert_eq!(loaded.cursors["euler-sextic-f"], json!(30_000));

        // Corrupt with wrong JSON types (arrays/strings) and verify clean recovery as well.
        fs::write(hub.dir.join("public_leases.json"), b"[\"not-an-object\"]").unwrap();
        fs::write(hub.dir.join("iroh_work_leases.json"), b"\"corrupt-string\"").unwrap();
        let mut loaded = restart(&loaded);
        assert!(loaded.leases.is_empty());
        assert_eq!(loaded.issued, 0);

        // Fresh leases succeed and rewrite valid JSON back to disk.
        let (lc, lv) = loaded.handle("POST", "/public/lease", creds, "", "");
        assert_eq!(lc, 200, "{lv:?}");
        assert_eq!(lv["problem"]["id"], json!("prob-recover-1"));
        let (wc, wv) = loaded.handle(
            "POST",
            "/work/lease",
            json!({"task": "oeis-a085053", "span": 2000}),
            "",
            "",
        );
        assert_eq!(wc, 200, "{wv:?}");
        assert_eq!(wv["lease_id"], json!(1));

        let reloaded = restart(&loaded);
        assert!(reloaded.leases.contains_key("prob-recover-1"));
        assert_eq!(reloaded.issued, 1);
        assert_eq!(reloaded.cursors["oeis-a085053"], json!(60_000_002_000i64));
    }

    #[test]
    fn concurrent_settlement_health_and_metrics_never_double_credit_or_break_chain() {
        let mut hub = test_hub("concurrent-settlement");
        let reg = hub.handle("POST", "/public/register", json!({"handle": "racer"}), "", "");
        assert_eq!(reg.0, 200, "{reg:?}");
        let creds = json!({
            "node_id": s(&reg.1, "node_id"),
            "node_token": s(&reg.1, "node_token")
        });

        let problem_ids = ["prob-c1", "prob-c2", "prob-c3", "prob-c4"];
        let problems: Vec<Value> = problem_ids
            .iter()
            .map(|id| json!({"id": id, "liquid_points": 46}))
            .collect();
        assert_eq!(
            hub.handle(
                "POST",
                "/public/queue/sync",
                json!({"problems": problems}),
                "test-secret",
                ""
            )
            .0,
            200
        );

        let mut sub_ids = Vec::with_capacity(problem_ids.len());
        for (idx, pid) in problem_ids.iter().enumerate() {
            let lease = hub.handle("POST", "/public/lease", creds.clone(), "", "");
            assert_eq!(lease.0, 200, "{lease:?}");
            assert_eq!(lease.1["problem"]["id"], json!(pid));
            let mut body = creds.clone();
            body["problem_id"] = json!(pid);
            body["llm_model"] = json!("m");
            body["lean_code"] = json!(format!("theorem t_{idx} : {idx} = {idx} := by rfl"));
            let sub = hub.handle("POST", "/public/submit", body, "", "");
            assert_eq!(sub.0, 200, "{sub:?}");
            sub_ids.push(s(&sub.1, "submission_id"));
        }

        let state = Arc::new(ServerState {
            hub: Mutex::new(hub),
            metrics: Metrics::new(),
            rate_limiter: RateLimiter::new(10_000),
            cors: CorsPolicy::from_extra_csv(None),
        });

        let replicas_per_sub = 4usize;
        let reader_threads = 4usize;
        let total_threads = sub_ids.len() * replicas_per_sub + reader_threads;
        let barrier = Arc::new(std::sync::Barrier::new(total_threads));

        let mut settle_handles = Vec::new();
        for (sub_idx, sub_id) in sub_ids.iter().enumerate() {
            for _ in 0..replicas_per_sub {
                let st = Arc::clone(&state);
                let b = Arc::clone(&barrier);
                let payload = serde_json::to_vec(&settle_body(sub_id, 46.0, (sub_idx + 1) as i64))
                    .unwrap();
                let expected_sub = sub_id.clone();
                settle_handles.push(std::thread::spawn(move || {
                    b.wait();
                    let resp = st.dispatch(HttpRequest {
                        method: "POST",
                        uri: "/public/settle",
                        body_bytes: Some(&payload),
                        origin: None,
                        secret: "test-secret",
                        bearer: "",
                        remote_ip: "127.0.0.1",
                    });
                    assert_eq!(resp.status, 200);
                    let val = match resp.body {
                        ResponseBody::Json(v) => v,
                        ResponseBody::Text { .. } => panic!("expected json settlement response"),
                    };
                    assert_eq!(val["ok"], json!(true));
                    assert_eq!(val["submission_id"], json!(expected_sub));
                    (
                        expected_sub,
                        val["idempotent_replay"].as_bool().unwrap_or(false),
                        val["ledger_index"].as_u64().unwrap(),
                        s(&val, "entry_hash"),
                    )
                }));
            }
        }

        let mut reader_handles = Vec::new();
        for _ in 0..reader_threads {
            let st = Arc::clone(&state);
            let b = Arc::clone(&barrier);
            reader_handles.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..16 {
                    let h = st.dispatch(HttpRequest {
                        method: "GET",
                        uri: "/health",
                        body_bytes: None,
                        origin: None,
                        secret: "",
                        bearer: "",
                        remote_ip: "127.0.0.1",
                    });
                    assert_eq!(h.status, 200);
                    match h.body {
                        ResponseBody::Json(v) => {
                            assert_eq!(v["ok"], json!(true));
                            assert_eq!(v["ledger_integrity_ok"], json!(true));
                        }
                        ResponseBody::Text { .. } => panic!("expected json health response"),
                    }

                    let m = st.dispatch(HttpRequest {
                        method: "GET",
                        uri: "/metrics",
                        body_bytes: None,
                        origin: None,
                        secret: "",
                        bearer: "",
                        remote_ip: "127.0.0.1",
                    });
                    assert_eq!(m.status, 200);
                    match m.body {
                        ResponseBody::Text { body, .. } => {
                            assert!(body.contains("lafto_hub_up 1\n"));
                            assert!(body.contains("lafto_hub_ledger_integrity_ok 1\n"));
                        }
                        ResponseBody::Json(_) => panic!("expected text metrics response"),
                    }
                }
            }));
        }

        let mut by_sub: BTreeMap<String, Vec<(bool, u64, String)>> = BTreeMap::new();
        for handle in settle_handles {
            let (sub_id, is_replay, idx, hash) = handle.join().unwrap();
            by_sub.entry(sub_id).or_default().push((is_replay, idx, hash));
        }
        for handle in reader_handles {
            handle.join().unwrap();
        }

        // Each submission was settled once and replayed cleanly for all remaining concurrent callers.
        for sub_id in &sub_ids {
            let results = &by_sub[sub_id];
            assert_eq!(results.len(), replicas_per_sub);
            let initial_count = results.iter().filter(|(replay, _, _)| !replay).count();
            assert_eq!(
                initial_count, 1,
                "expected exactly one initial settlement for {sub_id}, got {results:?}"
            );
            let (first_idx, first_hash) = (results[0].1, &results[0].2);
            for (_, idx, hash) in results {
                assert_eq!(*idx, first_idx);
                assert_eq!(hash, first_hash);
            }
        }

        let hub = state.hub.lock().unwrap();
        let raw_settled_count = hub
            .ledger
            .iter()
            .filter(|e| e["event"] == "proof_settled")
            .count();
        assert_eq!(raw_settled_count, sub_ids.len());
        assert_eq!(hub.settled_events().len(), sub_ids.len());
        assert_eq!(hub.integrity()["valid"], json!(true));
        let coord = hub.coordinator_totals();
        assert_eq!(coord["verified_proofs"], json!(4));
        assert_eq!(coord["protocol_fee_points"], json!(18.4));
        let rows = hub.leaderboard();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["verified_proofs"], json!(4));
        assert_eq!(rows[0]["net_contributor_credit"], json!(165.6));

        // Verify persisted ledger and aggregates after restart from disk.
        let reloaded = restart(&hub);
        assert!(reloaded.ledger_integrity_ok);
        assert_eq!(reloaded.integrity()["valid"], json!(true));
        assert_eq!(reloaded.settled_events().len(), sub_ids.len());
        assert_eq!(
            reloaded.coordinator_totals()["protocol_fee_points"],
            json!(18.4)
        );
        assert_eq!(reloaded.leaderboard()[0]["net_contributor_credit"], json!(165.6));
    }
}
