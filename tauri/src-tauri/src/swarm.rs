//! Hub clients — the Rust port of the mobile app's swarm modules.
//!
//! * the public-contributor protocol (`/public/register|lease|submit|node|info|leaderboard`),
//! * the worker endpoints (`/health`, `/heartbeat`, `/work/lease`, `/hit`),
//! * invite parsing (Iroh tickets, http(s) hub URLs, `leftafewthingsout://connect` deep links).
//!
//! BYO-LLM boundary: the client refuses any payload that looks like a local LLM key. Only the
//! hub-issued `node_token` ever leaves the device, as `Authorization: Bearer`. When the Iroh
//! tunnel is up, `base` is `http://127.0.0.1:17420` and everything flows over QUIC.

use std::{
    fmt,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

// Hub traffic has a different latency budget from LLM generation. Keep a dedicated
// pooled client so a dead tunnel cannot hold lease/heartbeat refreshes for three minutes.
const HUB_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const HUB_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HUB_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

fn hub_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let builder = reqwest::Client::builder();
            // Local mock validation must never inherit a proxy that reaches another machine.
            #[cfg(test)]
            let builder = builder.no_proxy();
            builder
                .user_agent(concat!("last-math-hub/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(HUB_CONNECT_TIMEOUT)
                .timeout(HUB_REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| format!("unable to initialize hub HTTP client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

async fn hub_json_request_cancellable(
    method: reqwest::Method,
    url: &str,
    body: Option<&Value>,
    bearer: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<Value, String> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err("Hub request cancelled".into());
    }
    if bearer.is_some_and(|token| looks_like_secret(token) && !token.starts_with("lafto_") && !token.starts_with("pub_")) {
        return Err("Refusing to send a node token that looks like a local LLM API key".into());
    }
    let client = hub_http_client()?;
    let encoded = body.map(encode_hub_body).transpose()?;
    let read_only = method == reqwest::Method::GET;
    let operation = async {
        for attempt in 0..=usize::from(read_only) {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err("Hub request cancelled".into());
            }
            let mut request = client.request(method.clone(), url);
            if let Some(token) = bearer { request = request.bearer_auth(token); }
            if let Some(bytes) = &encoded {
                request = request.header(reqwest::header::CONTENT_TYPE, "application/json").body(bytes.clone());
            }
            let mut response = match request.send().await {
                Ok(response) => response,
                Err(error) if read_only && attempt == 0 && (error.is_connect() || error.is_timeout()) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Err(error) => return Err(format!("hub unreachable: {error}")),
            };
            let status = response.status();
            // A lease/register/submit/hit may already have committed: never replay POST.
            // Do not shorten a server's explicit Retry-After instruction.
            if read_only && attempt == 0 && matches!(status.as_u16(), 502 | 503 | 504)
                && !response.headers().contains_key(reqwest::header::RETRY_AFTER) {
                drop(response);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            if response.content_length().is_some_and(|size| size > MAX_HUB_RESPONSE_BYTES as u64) {
                return Err("Hub response exceeds 4 MiB".into());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| "Unable to read hub response")? {
                if chunk.len() > MAX_HUB_RESPONSE_BYTES.saturating_sub(bytes.len()) {
                    return Err("Hub response exceeds 4 MiB".into());
                }
                bytes.extend_from_slice(&chunk);
            }
            let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| format!("Hub returned non-JSON HTTP {}", status.as_u16()))?;
            let object = parsed.as_object().ok_or_else(|| format!("Hub returned a non-object JSON payload (HTTP {})", status.as_u16()))?;
            if !status.is_success() || object.get("ok").and_then(Value::as_bool) == Some(false) {
                return Err(object.get("error").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| format!("HTTP {}", status.as_u16())));
            }
            return Ok(parsed);
        }
        Err("Hub request attempts exhausted".into())
    };
    let timed = tokio::time::timeout(HUB_REQUEST_TIMEOUT, operation);
    match cancel {
        Some(token) => tokio::select! {
            biased;
            _ = token.cancelled() => Err("Hub request cancelled".to_owned()),
            res = timed => res.map_err(|_| "Hub request exceeded 12-second deadline".to_owned())?,
        },
        None => timed
            .await
            .map_err(|_| "Hub request exceeded 12-second deadline".to_owned())?,
    }
}

// ───────────────────────────── secret guards ─────────────────────────────

const SECRET_PATTERNS: &[&str] = &[
    r"BEGIN\s+(?:RSA\s+|EC\s+|OPENSSH\s+|ENCRYPTED\s+)?PRIVATE KEY",
    r"\bIROH_SECRET\b",
    r"\bsk-ant-[A-Za-z0-9_-]{8,}",
    r"\bsk-[A-Za-z0-9_-]{16,}",
    r"\bAIza[A-Za-z0-9_-]{20,}",
    r"\bnvapi-[A-Za-z0-9_-]{8,}",
    r"\bxai-[A-Za-z0-9_-]{8,}",
    r"\bAKIA[A-Z0-9]{16}\b",
    r"\b(?:GEMINI|ANTHROPIC|OPENAI|XAI)_API_KEY\b",
    r"\b(?:api[_-]?key|private[_-]?key|secret[_-]?key)\s*[:=]",
    r"^[0-9a-fA-F]{64}$",
];

pub fn looks_like_secret(value: &str) -> bool {
    static PATTERNS: OnceLock<Result<RegexSet, regex::Error>> = OnceLock::new();
    match PATTERNS.get_or_init(|| RegexSet::new(SECRET_PATTERNS)) {
        Ok(set) => set.is_match(value),
        // Fail closed if the regex set cannot be compiled so secrets are never leaked.
        Err(_) => true,
    }
}

// Encode once and inspect those exact bytes before handing them to HTTP. Public
// submission payloads can contain 256 KiB of Lean; serializing/scanning at both
// the public method and transport layer did the same work repeatedly.
fn encode_hub_body(payload: &Value) -> Result<Vec<u8>, String> {
    let encoded = serde_json::to_vec(payload).map_err(|_| "Unable to encode hub request")?;
    let text = std::str::from_utf8(&encoded).map_err(|_| "Hub request JSON is not valid UTF-8")?;
    if looks_like_secret(text) {
        return Err("Refusing to send a request that looks like it contains a local LLM API key".into());
    }
    Ok(encoded)
}

#[cfg(test)]
fn assert_no_local_llm_secrets(payload: &Value) -> Result<(), String> {
    encode_hub_body(payload).map(|_| ())
}

// ───────────────────────────── Lean gate ─────────────────────────────

const MAX_LEAN_BYTES: usize = 262_144;
const MIN_LEAN_CHARS: usize = 16;

/// Mirror of the hub anti-cheat gate: rejects empty/short code, oversized payloads and
/// forbidden Lean tactics with the hub's reason strings.
pub fn validate_candidate_lean(lean_code: &str) -> Result<(), String> {
    let trimmed = lean_code.trim();
    if trimmed.chars().take(MIN_LEAN_CHARS).count() < MIN_LEAN_CHARS {
        return Err("empty_or_too_short_lean_code".into());
    }
    if lean_code.len() > MAX_LEAN_BYTES {
        return Err("lean_code_exceeds_256kib".into());
    }
    // Preserve error priority while scanning the three forbidden words once.
    // `sorry` has highest priority, so its original early rejection remains.
    let mut has_admit = false;
    let mut has_native_decide = false;
    for token in lean_code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        match token {
            "sorry" => return Err("forbidden_sorry".into()),
            "admit" => has_admit = true,
            "native_decide" => has_native_decide = true,
            _ => {}
        }
    }
    if has_admit {
        return Err("forbidden_admit".into());
    }
    if lean_code.lines().any(|l| l.trim_start().starts_with("axiom ")) {
        return Err("forbidden_axiom".into());
    }
    if has_native_decide {
        return Err("forbidden_native_decide".into());
    }
    if lean_code.lines().any(|l| l.trim_start().starts_with("#eval")) {
        return Err("forbidden_eval".into());
    }
    Ok(())
}

// ───────────────────────────── types ─────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FeeRecipient {
    pub handle: String,
    pub account: String,
    #[serde(default)]
    pub payout_address: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ProtocolEconomics {
    pub epoch: String,
    pub current_fee_bps: u64,
    #[serde(default)]
    pub steady_fee_bps: Option<u64>,
    pub planned_steady_fee_bps: u64,
    pub fee_denomination: String,
    pub settlement_model: String,
    pub coordinator_handle: String,
    pub fee_recipient: Option<FeeRecipient>,
}

impl ProtocolEconomics {
    /// "10.00% of verified points → @faddat (faddat)"
    pub fn describe(&self) -> String {
        let pct = |bps: u64| format!("{:.2}%", bps as f64 / 100.0);
        let who = self
            .fee_recipient
            .as_ref()
            .map(|r| format!("{} ({})", r.handle, r.account))
            .unwrap_or_else(|| self.coordinator_handle.clone());
        let steady = self.steady_fee_bps.unwrap_or(self.planned_steady_fee_bps);
        if steady != self.current_fee_bps && self.current_fee_bps == 0 {
            format!("{} now (waiver), {} at steady state → {who}", pct(self.current_fee_bps), pct(steady))
        } else {
            format!("{} of every verified proof's points → {who}", pct(self.current_fee_bps))
        }
    }
}

pub fn parse_economics(raw: &Value) -> ProtocolEconomics {
    let s = |k: &str, d: &str| raw[k].as_str().unwrap_or(d).to_string();
    let n = |k: &str, d: u64| raw[k].as_u64().unwrap_or(d);
    ProtocolEconomics {
        epoch: s("epoch", "genesis-v1"),
        current_fee_bps: n("current_fee_bps", 0),
        steady_fee_bps: raw["steady_fee_bps"].as_u64(),
        planned_steady_fee_bps: n("planned_steady_fee_bps", 500),
        fee_denomination: s("fee_denomination", "liquid_points_credit"),
        settlement_model: s("settlement_model", "sha256-hash-chained-proof-of-useful-math"),
        coordinator_handle: s("coordinator_handle", "@faddat"),
        fee_recipient: raw["fee_recipient"].as_object().map(|o| FeeRecipient {
            handle: o.get("handle").and_then(Value::as_str).unwrap_or("@faddat").to_string(),
            account: o.get("account").and_then(Value::as_str).unwrap_or("faddat").to_string(),
            payout_address: o.get("payout_address").and_then(Value::as_str).unwrap_or("").to_string(),
        }),
    }
}

/// Hub-issued identity. `node_token` is a secret: the Debug impl masks it.
#[derive(Clone, Serialize, Deserialize)]
pub struct PublicNodeCredentials {
    pub node_id: String,
    pub node_token: String,
    pub handle: String,
    #[serde(default)]
    pub payout_address: Option<String>,
}

impl std::fmt::Debug for PublicNodeCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicNodeCredentials")
            .field("node_id", &self.node_id)
            .field("handle", &self.handle)
            .field("node_token", &crate::accounts::mask_credential(&self.node_token))
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicProblemLease {
    pub node_id: String,
    pub handle: String,
    pub problem_id: String,
    pub liquid_points: f64,
    pub code_lines: u64,
    pub commit_date: Option<String>,
    pub statement_raw_url: String,
    pub expires_at: u64,
    pub ttl_sec: u64,
    pub economics: ProtocolEconomics,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicSubmissionReceipt {
    pub submission_id: String,
    pub problem_id: String,
    pub proof_sha256: String,
    pub status: String,
    pub protocol_fee_bps: u64,
    pub estimated_liquid_points: f64,
    pub ledger_index: u64,
    pub entry_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LeaderboardEntry {
    pub handle: String,
    pub payout_address: String,
    pub verified_proofs: u64,
    pub gross_liquid_points: f64,
    pub protocol_fee_points: f64,
    pub net_contributor_credit: f64,
    pub last_receipt_seq: Option<Value>,
}

fn parse_leaderboard_row(raw: &Value) -> Option<LeaderboardEntry> {
    let handle = raw["handle"].as_str()?.trim();
    if handle.is_empty() {
        return None;
    }
    let last = match &raw["last_receipt_seq"] {
        Value::Null => None,
        v if v.is_number() || (v.is_string() && v.as_str().is_some_and(|s| !s.trim().is_empty())) => Some(v.clone()),
        _ => None,
    };
    Some(LeaderboardEntry {
        handle: handle.to_string(),
        payout_address: raw["payout_address"].as_str().unwrap_or("").to_string(),
        verified_proofs: raw["verified_proofs"].as_u64().unwrap_or(0),
        gross_liquid_points: raw["gross_liquid_points"].as_f64().unwrap_or(0.0),
        protocol_fee_points: raw["protocol_fee_points"].as_f64().unwrap_or(0.0),
        net_contributor_credit: raw["net_contributor_credit"].as_f64().unwrap_or(0.0),
        last_receipt_seq: last,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct PublicInfo {
    pub ok: bool,
    pub protocol: String,
    pub economics: ProtocolEconomics,
    pub public_nodes_online: u64,
    pub public_nodes_registered: u64,
    pub public_queue_depth: u64,
    pub ledger_length: u64,
    pub ledger_head_sha256: String,
    pub top_contributors: Vec<LeaderboardEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Leaderboard {
    pub economics: ProtocolEconomics,
    pub ledger_length: u64,
    pub ledger_head_sha256: String,
    pub coordinator: Value,
    pub rows: Vec<LeaderboardEntry>,
}

// ───────────────────────────── public node client ─────────────────────────────

pub struct PublicNodeClient {
    base: String,
}

impl PublicNodeClient {
    /// `base` must be an http(s) URL without embedded credentials.
    pub fn new(base: &str) -> Result<Self, String> {
        let u = url::Url::parse(base.trim()).map_err(|_| "hub URL is not a valid URL".to_string())?;
        if !matches!(u.scheme(), "http" | "https") {
            return Err("hub URL must be http or https".into());
        }
        if !u.username().is_empty() || u.password().is_some() {
            return Err("hub URL must not contain credentials".into());
        }
        if u.query().is_some() || u.fragment().is_some() {
            return Err("hub URL must not contain a query or fragment".into());
        }
        Ok(Self { base: base.trim().trim_end_matches('/').to_string() })
    }

    #[allow(dead_code)]
    pub fn base(&self) -> &str {
        &self.base
    }

    async fn request(&self, method: &str, path: &str, body: Option<&Value>, bearer: Option<&str>) -> Result<Value, String> {
        self.request_cancellable(method, path, body, bearer, None).await
    }

    async fn request_cancellable(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        bearer: Option<&str>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value, String> {
        let method = method.parse().map_err(|_| "bad method")?;
        hub_json_request_cancellable(method, &format!("{}{}", self.base, path), body, bearer, cancel).await
    }

    pub async fn register(&self, handle: &str, payout_address: &str, llm_provider: &str, capabilities: &[&str]) -> Result<PublicNodeCredentials, String> {
        let handle = handle.trim();
        let provider = llm_provider.trim();
        let payout = payout_address.trim();
        if handle.is_empty() {
            return Err("handle is required".into());
        }
        if provider.is_empty() {
            return Err("llmProvider is required".into());
        }
        let caps: Vec<String> = if capabilities.is_empty() { vec!["byo-llm".into(), "lean4-proof".into()] } else { capabilities.iter().map(|s| s.to_string()).collect() };
        let payload = json!({"handle": handle, "payout_address": payout, "llm_provider": provider, "capabilities": caps});
        let body = self.request("POST", "/public/register", Some(&payload), None).await?;
        let (Some(node_id), Some(node_token)) = (body["node_id"].as_str(), body["node_token"].as_str()) else {
            return Err("Registration response missing node_id or node_token".into());
        };
        Ok(PublicNodeCredentials {
            node_id: node_id.to_string(),
            node_token: node_token.to_string(),
            handle: body["handle"].as_str().unwrap_or(handle).to_string(),
            payout_address: Some(body["payout_address"].as_str().unwrap_or(payout).to_string()).filter(|p| !p.is_empty()),
        })
    }

    pub async fn lease(&self, creds: &PublicNodeCredentials, ttl_sec: Option<u64>) -> Result<PublicProblemLease, String> {
        self.lease_inner(creds, ttl_sec, None).await
    }

    pub async fn lease_cancellable(
        &self,
        creds: &PublicNodeCredentials,
        ttl_sec: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<PublicProblemLease, String> {
        self.lease_inner(creds, ttl_sec, Some(cancel)).await
    }

    /// Gate a public problem lease on [`ComputeGuard`] before making any hub request.
    pub async fn lease_gated(
        &self,
        creds: &PublicNodeCredentials,
        ttl_sec: Option<u64>,
        guard: &ComputeGuard,
        cancel: Option<&CancellationToken>,
    ) -> Result<PublicProblemLease, String> {
        if let Some(reason) = guard.network_pause_reason() {
            return Err(format!("Swarm lease paused: {reason}"));
        }
        if let Some(reason) = guard.compute_pause_reason() {
            return Err(format!("Swarm lease paused: {reason}"));
        }
        self.lease_inner(creds, ttl_sec, cancel).await
    }

    async fn lease_inner(
        &self,
        creds: &PublicNodeCredentials,
        ttl_sec: Option<u64>,
        cancel: Option<&CancellationToken>,
    ) -> Result<PublicProblemLease, String> {
        let ttl_sec = ttl_sec.unwrap_or(900).clamp(120, 3600);
        let payload = json!({"node_id": creds.node_id, "ttl_sec": ttl_sec});
        let body = self
            .request_cancellable("POST", "/public/lease", Some(&payload), Some(&creds.node_token), cancel)
            .await?;
        parse_public_lease(&body, creds, ttl_sec, crate::hunter::now_ms() / 1000)
    }

    pub async fn submit(&self, creds: &PublicNodeCredentials, problem_id: &str, lean_code: &str, llm_model: &str) -> Result<PublicSubmissionReceipt, String> {
        self.submit_inner(creds, problem_id, lean_code, llm_model, None).await
    }

    pub async fn submit_cancellable(
        &self,
        creds: &PublicNodeCredentials,
        problem_id: &str,
        lean_code: &str,
        llm_model: &str,
        cancel: &CancellationToken,
    ) -> Result<PublicSubmissionReceipt, String> {
        self.submit_inner(creds, problem_id, lean_code, llm_model, Some(cancel)).await
    }

    async fn submit_inner(
        &self,
        creds: &PublicNodeCredentials,
        problem_id: &str,
        lean_code: &str,
        llm_model: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<PublicSubmissionReceipt, String> {
        let problem_id = problem_id.trim();
        let model = llm_model.trim();
        if problem_id.is_empty() {
            return Err("problemId is required".into());
        }
        if model.is_empty() {
            return Err("llmModel is required".into());
        }
        if looks_like_secret(model) || looks_like_secret(problem_id) {
            return Err("Refusing to submit a field that looks like a local LLM API key".into());
        }
        validate_candidate_lean(lean_code)?;
        let payload = json!({"node_id": creds.node_id, "problem_id": problem_id, "lean_code": lean_code, "llm_model": model});
        let body = self
            .request_cancellable("POST", "/public/submit", Some(&payload), Some(&creds.node_token), cancel)
            .await?;
        Ok(PublicSubmissionReceipt {
            submission_id: body["submission_id"].as_str().unwrap_or("").to_string(),
            problem_id: body["problem_id"].as_str().unwrap_or(problem_id).to_string(),
            proof_sha256: body["proof_sha256"].as_str().unwrap_or("").to_string(),
            status: body["status"].as_str().unwrap_or("queued_for_verify").to_string(),
            protocol_fee_bps: body["protocol_fee_bps"].as_u64().unwrap_or(0),
            estimated_liquid_points: body["estimated_liquid_points"].as_f64().unwrap_or(0.0),
            ledger_index: body["ledger_index"].as_u64().unwrap_or(0),
            entry_hash: body["entry_hash"].as_str().unwrap_or("").to_string(),
        })
    }

    /// `GET /public/node/<id>` — submissions with their Lean verification status / feedback.
    pub async fn node(&self, node_id: &str) -> Result<Value, String> {
        self.node_inner(node_id, None).await
    }

    pub async fn node_cancellable(&self, node_id: &str, cancel: &CancellationToken) -> Result<Value, String> {
        self.node_inner(node_id, Some(cancel)).await
    }

    async fn node_inner(&self, node_id: &str, cancel: Option<&CancellationToken>) -> Result<Value, String> {
        let mut p = String::new();
        for b in node_id.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') {
                p.push(b as char);
            }
        }
        self.request_cancellable("GET", &format!("/public/node/{p}"), None, None, cancel).await
    }

    #[allow(dead_code)]
    pub async fn info(&self) -> Result<PublicInfo, String> {
        let body = self.request("GET", "/public/info", None, None).await?;
        Ok(PublicInfo {
            ok: body["ok"].as_bool().unwrap_or(false),
            protocol: body["protocol"].as_str().unwrap_or("leftafewthingsout-public-node-v1").to_string(),
            economics: parse_economics(&body["economics"]),
            public_nodes_online: body["public_nodes_online"].as_u64().unwrap_or(0),
            public_nodes_registered: body["public_nodes_registered"].as_u64().unwrap_or(0),
            public_queue_depth: body["public_queue_depth"].as_u64().unwrap_or(0),
            ledger_length: body["ledger_length"].as_u64().unwrap_or(0),
            ledger_head_sha256: body["ledger_head_sha256"].as_str().unwrap_or("").to_string(),
            top_contributors: body["top_contributors"].as_array().map(|a| a.iter().filter_map(parse_leaderboard_row).collect()).unwrap_or_default(),
        })
    }

    pub async fn leaderboard(&self) -> Result<Leaderboard, String> {
        let body = self.request("GET", "/public/leaderboard", None, None).await?;
        Ok(Leaderboard {
            economics: parse_economics(&body["economics"]),
            ledger_length: body["ledger_length"].as_u64().unwrap_or(0),
            ledger_head_sha256: body["ledger_head_sha256"].as_str().unwrap_or("").to_string(),
            coordinator: body["coordinator"].clone(),
            rows: body["leaderboard"].as_array().map(|a| a.iter().filter_map(parse_leaderboard_row).collect()).unwrap_or_default(),
        })
    }
}

// Reject malformed or already expired assignments before fetching statements or
// spending model tokens. This validates receipt-time freshness only: consumers
// must still respect the deadline while working on the proof.
fn parse_public_lease(body: &Value, creds: &PublicNodeCredentials, requested_ttl: u64, now_secs: u64) -> Result<PublicProblemLease, String> {
    if body["ok"] != true || body["node_id"].as_str() != Some(creds.node_id.as_str()) {
        return Err("Lease response does not belong to this public node".into());
    }
    let problem_id = body["problem"]["id"].as_str().ok_or("Lease response missing problem.id")?;
    if !(2..=96).contains(&problem_id.len())
        || !problem_id.as_bytes()[0].is_ascii_alphanumeric()
        || !problem_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return Err("Lease response has invalid problem.id".into());
    }
    let ttl_sec = body["ttl_sec"].as_u64().ok_or("Lease response missing ttl_sec")?;
    if ttl_sec != requested_ttl.clamp(120, 3600) {
        return Err("Lease response has unexpected ttl_sec".into());
    }
    let expires_at = body["expires_at"].as_u64().ok_or("Lease response missing expires_at")?;
    if expires_at <= now_secs {
        return Err("Public problem lease has already expired; check the device clock".into());
    }
    let statement_raw_url = body["statement_raw_url"].as_str().ok_or("Lease response missing statement_raw_url")?;
    let url = url::Url::parse(statement_raw_url).map_err(|_| "Lease response has invalid statement URL")?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return Err("Lease statement URL must be HTTP(S) without embedded credentials".into());
    }
    Ok(PublicProblemLease {
        node_id: creds.node_id.clone(),
        handle: body["handle"].as_str().unwrap_or(&creds.handle).to_owned(),
        problem_id: problem_id.to_owned(),
        liquid_points: body["problem"]["liquid_points"].as_f64().unwrap_or(46.0),
        code_lines: body["problem"]["code_lines"].as_u64().unwrap_or(0),
        commit_date: body["problem"]["commit_date"].as_str().map(str::to_owned),
        statement_raw_url: statement_raw_url.to_owned(),
        expires_at,
        ttl_sec,
        economics: parse_economics(&body["economics"]),
    })
}

// ───────────────────────── mobile resource policy / compute guard ─────────────────────────

/// Normalized thermal severity levels matching iOS `ProcessInfo.ThermalState`
/// and Android `PowerManager.THERMAL_STATUS_*`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalLevel {
    #[default]
    Nominal,
    Fair,
    Serious,
    Critical,
}

impl ThermalLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Fair => "fair",
            Self::Serious => "serious",
            Self::Critical => "critical",
        }
    }
}

impl fmt::Display for ThermalLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Live device telemetry evaluated by [`MobileResourcePolicy`] and [`ComputeGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceResourceState {
    pub on_battery: bool,
    /// Current battery charge percentage (`0..=100`), if reported by the host OS.
    pub battery_pct: Option<u8>,
    pub thermal_level: ThermalLevel,
    pub metered_network: bool,
}

impl Default for DeviceResourceState {
    fn default() -> Self {
        Self {
            on_battery: false,
            battery_pct: None,
            thermal_level: ThermalLevel::Nominal,
            metered_network: false,
        }
    }
}

/// Reason compute or swarm network activity is automatically paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputePauseReason {
    ThermalThrottling {
        current: ThermalLevel,
        max_allowed: ThermalLevel,
    },
    LowBattery {
        current_pct: u8,
        min_pct: u8,
    },
    OnBattery,
    MeteredNetwork,
}

impl fmt::Display for ComputePauseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ThermalThrottling { current, max_allowed } => {
                write!(f, "thermal throttling ({current} exceeds {max_allowed})")
            }
            Self::LowBattery { current_pct, min_pct } => {
                write!(f, "low battery ({current_pct}% below {min_pct}% minimum)")
            }
            Self::OnBattery => f.write_str("running on battery"),
            Self::MeteredNetwork => f.write_str("metered network"),
        }
    }
}

/// Policy controlling automatic pausing of CPU/GPU hunting and metered swarm traffic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileResourcePolicy {
    pub allow_on_battery: bool,
    pub min_battery_pct: u8,
    pub max_thermal_level: ThermalLevel,
    pub allow_metered_network: bool,
    /// Explicit user override that bypasses automatic resource pauses.
    #[serde(default)]
    pub override_pause: bool,
}

impl Default for MobileResourcePolicy {
    fn default() -> Self {
        Self {
            allow_on_battery: false,
            min_battery_pct: 30,
            max_thermal_level: ThermalLevel::Fair,
            allow_metered_network: false,
            override_pause: false,
        }
    }
}

/// Point-in-time status snapshot emitted by [`MobileResourcePolicy::gate_status`] / [`ComputeGuard::status`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmGateStatus {
    pub compute_paused: bool,
    pub network_paused: bool,
    pub overridden: bool,
    pub pause_reason: Option<ComputePauseReason>,
    pub status_label: String,
}

impl MobileResourcePolicy {
    /// Returns the highest-priority reason CPU/GPU compute must pause, or `None` if allowed.
    ///
    /// Thermal throttling takes priority over battery constraints. Setting `override_pause = true`
    /// explicitly bypasses automatic pausing.
    pub fn compute_pause_reason(&self, state: &DeviceResourceState) -> Option<ComputePauseReason> {
        if self.override_pause {
            return None;
        }
        if state.thermal_level > self.max_thermal_level {
            return Some(ComputePauseReason::ThermalThrottling {
                current: state.thermal_level,
                max_allowed: self.max_thermal_level,
            });
        }
        if let Some(pct) = state.battery_pct {
            if pct < self.min_battery_pct {
                return Some(ComputePauseReason::LowBattery {
                    current_pct: pct,
                    min_pct: self.min_battery_pct,
                });
            }
        }
        if state.on_battery && !self.allow_on_battery {
            return Some(ComputePauseReason::OnBattery);
        }
        None
    }

    /// Returns `true` when CPU/GPU hunting should pause under thermal or battery constraints.
    pub fn should_pause_compute(&self, state: &DeviceResourceState) -> bool {
        self.compute_pause_reason(state).is_some()
    }

    /// Returns `Some(ComputePauseReason::MeteredNetwork)` when metered traffic is disallowed.
    pub fn network_pause_reason(&self, state: &DeviceResourceState) -> Option<ComputePauseReason> {
        if self.override_pause {
            return None;
        }
        (state.metered_network && !self.allow_metered_network)
            .then_some(ComputePauseReason::MeteredNetwork)
    }

    /// Returns `true` when swarm network traffic should pause on a metered connection.
    pub fn should_pause_network(&self, state: &DeviceResourceState) -> bool {
        self.network_pause_reason(state).is_some()
    }

    /// Combined gating status for swarm health and UI reporting.
    pub fn gate_status(&self, state: &DeviceResourceState) -> SwarmGateStatus {
        let compute_reason = self.compute_pause_reason(state);
        let network_reason = self.network_pause_reason(state);
        let pause_reason = compute_reason.or(network_reason);
        let status_label = match pause_reason {
            Some(reason) => format!("paused ({reason})"),
            None if self.override_pause => "active (override)".to_owned(),
            None => "active".to_owned(),
        };
        SwarmGateStatus {
            compute_paused: compute_reason.is_some(),
            network_paused: network_reason.is_some(),
            overridden: self.override_pause,
            pause_reason,
            status_label,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ComputeGuardState {
    policy: MobileResourcePolicy,
    device: DeviceResourceState,
}

/// Thread-safe mobile compute/network guard shared between swarm transport and prover loops.
#[derive(Debug, Default)]
pub struct ComputeGuard {
    inner: Mutex<ComputeGuardState>,
}

impl ComputeGuard {
    pub fn new(policy: MobileResourcePolicy) -> Self {
        Self::with_state(policy, DeviceResourceState::default())
    }

    pub fn with_state(policy: MobileResourcePolicy, device: DeviceResourceState) -> Self {
        Self {
            inner: Mutex::new(ComputeGuardState { policy, device }),
        }
    }

    pub fn policy(&self) -> MobileResourcePolicy {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).policy.clone()
    }

    pub fn set_policy(&self, policy: MobileResourcePolicy) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).policy = policy;
    }

    pub fn device_state(&self) -> DeviceResourceState {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).device
    }

    pub fn update_device_state(&self, device: DeviceResourceState) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).device = device;
    }

    pub fn set_override(&self, override_pause: bool) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).policy.override_pause = override_pause;
    }

    pub fn compute_pause_reason(&self) -> Option<ComputePauseReason> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.policy.compute_pause_reason(&guard.device)
    }

    pub fn should_pause_compute(&self) -> bool {
        self.compute_pause_reason().is_some()
    }

    pub fn network_pause_reason(&self) -> Option<ComputePauseReason> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.policy.network_pause_reason(&guard.device)
    }

    pub fn should_pause_network(&self) -> bool {
        self.network_pause_reason().is_some()
    }

    pub fn status(&self) -> SwarmGateStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.policy.gate_status(&guard.device)
    }
}

// ───────────────────────────── worker endpoints ─────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ClusterHealth {
    pub nodes_online: u64,
    pub leases_issued: u64,
    pub hits_count: u64,
    pub status_label: String,
}

pub fn summarize_health(j: &Value) -> ClusterHealth {
    let obj = match j.as_object() {
        Some(o) => o,
        None => return ClusterHealth { status_label: "unavailable".into(), ..Default::default() },
    };
    let nn = |keys: &[&str]| keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_f64)).map(|v| if v < 0.0 { 0 } else { v.floor() as u64 }).unwrap_or(0);
    let mut nodes_online = nn(&["peers_online", "nodes_online", "nodesOnline"]);
    if nodes_online == 0 {
        if let Some(p) = obj.get("peers").and_then(Value::as_object) {
            nodes_online = p.len() as u64;
        }
    }
    let status_label = if obj.get("ok").and_then(Value::as_bool) == Some(false) { "offline" } else if nodes_online == 0 { "idle" } else { "healthy" };
    ClusterHealth { nodes_online, leases_issued: nn(&["leases_issued", "leasesIssued"]), hits_count: nn(&["hits_count", "hitsCount"]), status_label: status_label.into() }
}

/// Summarize cluster health with local [`ComputeGuard`] gating applied to `status_label`.
pub fn summarize_health_with_guard(j: &Value, guard: &ComputeGuard) -> ClusterHealth {
    let mut summary = summarize_health(j);
    if !matches!(summary.status_label.as_str(), "offline" | "unavailable") {
        let gate = guard.status();
        if let Some(reason) = gate.pause_reason {
            summary.status_label = format!("paused ({reason})");
        }
    }
    summary
}

pub async fn fetch_health(hub_url: &str) -> Result<Value, String> {
    PublicNodeClient::new(hub_url)?.request("GET", "/health", None, None).await
}

pub async fn fetch_health_cancellable(hub_url: &str, cancel: &CancellationToken) -> Result<Value, String> {
    PublicNodeClient::new(hub_url)?
        .request_cancellable("GET", "/health", None, None, Some(cancel))
        .await
}

pub async fn post_heartbeat(hub_url: &str, payload: &Value) -> Result<Value, String> {
    PublicNodeClient::new(hub_url)?.request("POST", "/heartbeat", Some(payload), None).await
}

pub async fn post_heartbeat_cancellable(
    hub_url: &str,
    payload: &Value,
    cancel: &CancellationToken,
) -> Result<Value, String> {
    PublicNodeClient::new(hub_url)?
        .request_cancellable("POST", "/heartbeat", Some(payload), None, Some(cancel))
        .await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkLease {
    pub lease_id: u64,
    /// Decimal strings: the ranges exceed JS safe integers and are kept as text for the UI.
    pub start: String,
    pub end: String,
}

// Accept the hub's integer JSON and the decimal-string representation used by
// large-range transports, without rounding through f64 or accepting signed values.
fn lease_bound(value: &Value) -> Option<u128> {
    match value {
        Value::String(text) if !text.is_empty() && text.len() <= 39
            && text.bytes().all(|byte| byte.is_ascii_digit()) => text.parse().ok(),
        Value::Number(number) => number.as_u64().map(u128::from),
        _ => None,
    }
}

fn parse_work_lease(j: &Value, peer_id: &str, task: &str, requested_span: u64) -> Option<WorkLease> {
    if j["ok"] != true || j["task"].as_str()? != task
        || j["peer"].as_str()? != peer_id.chars().take(64).collect::<String>() {
        return None;
    }
    let lease_id = j["lease_id"].as_u64().filter(|id| *id != 0)?;
    let span = requested_span.clamp(1_000, 500_000_000);
    if j["span"].as_u64()? != span { return None; }
    let start = lease_bound(&j["start"])?;
    let end = lease_bound(&j["end"])?;
    let step = if task == "oeis-a000215" { 2u128 } else { 1 };
    if end.checked_sub(start)? != u128::from(span) * step
        || (step == 2 && start & 1 == 0) {
        return None;
    }
    Some(WorkLease { lease_id, start: start.to_string(), end: end.to_string() })
}

pub async fn lease_work_block(hub_url: &str, peer_id: &str, task: &str, span: u64) -> Option<WorkLease> {
    lease_work_block_inner(hub_url, peer_id, task, span, None).await
}

pub async fn lease_work_block_cancellable(
    hub_url: &str,
    peer_id: &str,
    task: &str,
    span: u64,
    cancel: &CancellationToken,
) -> Option<WorkLease> {
    lease_work_block_inner(hub_url, peer_id, task, span, Some(cancel)).await
}

/// Gate a numerical work lease on [`ComputeGuard`] before contacting the hub.
pub async fn lease_work_block_gated(
    hub_url: &str,
    peer_id: &str,
    task: &str,
    span: u64,
    guard: &ComputeGuard,
    cancel: Option<&CancellationToken>,
) -> Result<Option<WorkLease>, String> {
    if let Some(reason) = guard.compute_pause_reason() {
        return Err(format!("Compute work lease paused: {reason}"));
    }
    if let Some(reason) = guard.network_pause_reason() {
        return Err(format!("Compute work lease paused: {reason}"));
    }
    Ok(lease_work_block_inner(hub_url, peer_id, task, span, cancel).await)
}

async fn lease_work_block_inner(
    hub_url: &str,
    peer_id: &str,
    task: &str,
    span: u64,
    cancel: Option<&CancellationToken>,
) -> Option<WorkLease> {
    // Bound before encoding as well: a u64 above i64::MAX must not trigger the
    // Rust hub's fallback when it reads the span as a signed integer.
    let span = span.clamp(1_000, 500_000_000);
    let payload = json!({"peer": peer_id, "task": task, "span": span});
    let j = PublicNodeClient::new(hub_url)
        .ok()?
        .request_cancellable("POST", "/work/lease", Some(&payload), None, cancel)
        .await
        .ok()?;
    parse_work_lease(&j, peer_id, task, span)
}

/// Report a verified hit; returns whether the hub accepted it.
pub async fn report_hit(hub_url: &str, peer_id: &str, hit: &Value) -> bool {
    let Ok(client) = PublicNodeClient::new(hub_url) else { return false; };
    client.request("POST", "/hit", Some(&json!({"peer": peer_id, "hit": hit})), None).await.is_ok()
}

/// Cancellable variant of [`report_hit`].
pub async fn report_hit_cancellable(
    hub_url: &str,
    peer_id: &str,
    hit: &Value,
    cancel: &CancellationToken,
) -> bool {
    let Ok(client) = PublicNodeClient::new(hub_url) else { return false; };
    client
        .request_cancellable("POST", "/hit", Some(&json!({"peer": peer_id, "hit": hit})), None, Some(cancel))
        .await
        .is_ok()
}

// ───────────────────────────── invites ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Invite {
    HttpHub { hub_url: String, #[serde(default, skip_serializing_if = "Option::is_none")] iroh_ticket: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] label: Option<String> },
    IrohTicket { ticket: String, #[serde(default, skip_serializing_if = "Option::is_none")] label: Option<String> },
}

const IROH_TICKET_RE: &str = r"^(?:endpoint|node)[A-Za-z2-7]{16,}$";

pub fn is_iroh_ticket(value: &str) -> bool {
    static RE: OnceLock<Result<Regex, regex::Error>> = OnceLock::new();
    match RE.get_or_init(|| Regex::new(IROH_TICKET_RE)) {
        Ok(re) => re.is_match(value),
        Err(_) => false,
    }
}

fn parse_http_hub_url(value: &str) -> Option<String> {
    let u = url::Url::parse(value).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() || !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    if looks_like_secret(&u.to_string()) {
        return None;
    }
    for (k, v) in u.query_pairs() {
        if looks_like_secret(&format!("{k}={v}")) {
            return None;
        }
    }
    let s = u.to_string();
    let s = s.trim_end_matches('/');
    Some(if s == u.origin().ascii_serialization() { u.origin().ascii_serialization() } else { s.to_string() })
}

fn optional_label(raw: Option<&str>) -> Option<String> {
    let l = raw?.trim();
    (!l.is_empty()).then(|| l.chars().take(64).collect())
}

fn parse_deep_link(input: &str) -> Result<Invite, String> {
    let u = url::Url::parse(input).map_err(|_| "Malformed deep link".to_string())?;
    if u.scheme() != "leftafewthingsout" {
        return Err("Deep link must use the leftafewthingsout scheme".into());
    }
    let host_or_path = if !u.host_str().unwrap_or("").is_empty() { u.host_str().unwrap_or("").to_string() } else { u.path().trim_start_matches('/').to_string() };
    if !host_or_path.eq_ignore_ascii_case("connect") {
        return Err("Deep link path must be connect".into());
    }
    let q = u.query_pairs().into_owned().collect::<Vec<_>>();
    let get = |k: &str| q.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let (hub_raw, ticket_raw, label_raw) = (get("hub"), get("ticket"), get("label"));
    for v in [hub_raw, ticket_raw, label_raw].into_iter().flatten() {
        if looks_like_secret(v) {
            return Err("Invite contains a secret and was rejected".into());
        }
    }
    let hub_url = hub_raw.map(str::trim).map(parse_http_hub_url);
    if hub_raw.is_some() && hub_url.as_ref().is_some_and(Option::is_none) {
        return Err("Deep link hub must be an http or https URL".into());
    }
    let ticket = ticket_raw.map(str::trim);
    if ticket.is_some_and(|t| !is_iroh_ticket(t)) {
        return Err("Deep link ticket is not a valid Iroh node ticket".into());
    }
    let ticket = ticket.map(str::to_string);
    match hub_url.flatten() {
        Some(h) => Ok(Invite::HttpHub { hub_url: h, iroh_ticket: ticket, label: optional_label(label_raw) }),
        None => match ticket {
            Some(t) => Ok(Invite::IrohTicket { ticket: t, label: optional_label(label_raw) }),
            None => Err("Deep link must include a hub URL or Iroh ticket".into()),
        },
    }
}

/// Parse an invite: an Iroh ticket, an http(s) hub URL, or a `leftafewthingsout://connect` link.
pub fn parse_invite(input: &str) -> Result<Invite, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Invite is empty".into());
    }
    if looks_like_secret(trimmed) {
        return Err("Invite contains a secret and was rejected".into());
    }
    if is_iroh_ticket(trimmed) {
        return Ok(Invite::IrohTicket { ticket: trimmed.to_string(), label: None });
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return parse_http_hub_url(trimmed).map(|hub_url| Invite::HttpHub { hub_url, iroh_ticket: None, label: None }).ok_or_else(|| "Hub URL is invalid or contains credentials".to_string());
    }
    if lower.starts_with("leftafewthingsout:") {
        return parse_deep_link(trimmed);
    }
    Err("Invite must be an Iroh node ticket, http(s) hub URL, or leftafewthingsout deep link".into())
}

/// Deterministic disjoint 100M-wide lane per device, starting at 50B (FNV-1a of the device id).
pub fn derive_disjoint_cursors(device_id: &str) -> (u128, u64) {
    let mut hash: u32 = 2_166_136_261;
    for b in device_id.bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    let slot = hash as u128 % 1000;
    let offset = 50_000_000_000u128 + slot * 100_000_000;
    (offset | 1, offset as u64)
}

pub fn format_throughput(ops_per_sec: f64) -> String {
    let trim = |v: f64, d: usize| format!("{:.*}", d, v).trim_end_matches('0').trim_end_matches('.').to_string();
    if !ops_per_sec.is_finite() || ops_per_sec < 0.0 {
        return "0 H/s".into();
    }
    if ops_per_sec >= 1e9 {
        return format!("{} GH/s", trim(ops_per_sec / 1e9, 2));
    }
    if ops_per_sec >= 1e6 {
        return format!("{} MH/s", trim(ops_per_sec / 1e6, 2));
    }
    if ops_per_sec >= 1e3 {
        return format!("{} kH/s", trim(ops_per_sec / 1e3, 2));
    }
    if ops_per_sec.fract() == 0.0 {
        return format!("{} H/s", ops_per_sec as u64);
    }
    format!("{} H/s", trim(ops_per_sec, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TICKET: &str = "nodeabcdefghijklmnopqrstuvwxyz234567";

    #[test]
    fn lean_gate_matches_the_hub_reasons() {
        assert!(validate_candidate_lean("import Mathlib\ntheorem main : True := by\n  trivial\n").is_ok());
        assert_eq!(validate_candidate_lean("").unwrap_err(), "empty_or_too_short_lean_code");
        assert_eq!(validate_candidate_lean("   \n  ").unwrap_err(), "empty_or_too_short_lean_code");
        assert_eq!(validate_candidate_lean("short").unwrap_err(), "empty_or_too_short_lean_code");
        assert_eq!(validate_candidate_lean("theorem main : True := by sorry\n-- padding text").unwrap_err(), "forbidden_sorry");
        assert_eq!(validate_candidate_lean("theorem main : True := by admit\n-- padding text").unwrap_err(), "forbidden_admit");
        assert_eq!(validate_candidate_lean("theorem main : True := by native_decide\n-- pad").unwrap_err(), "forbidden_native_decide");
        assert_eq!(validate_candidate_lean("axiom cheat : False\ntheorem main : True := by trivial\n").unwrap_err(), "forbidden_axiom");
        assert_eq!(validate_candidate_lean("#eval 1 + 1\ntheorem main : True := by trivial\n").unwrap_err(), "forbidden_eval");
        assert_eq!(validate_candidate_lean(&"x".repeat(262_145)).unwrap_err(), "lean_code_exceeds_256kib");
    }

    #[test]
    fn secret_guard_catches_keys_but_not_node_tokens() {
        for s in ["sk-abcdefghijklmnopqrstuvwxyz123456", "sk-ant-api03-abcdefghijklmnopqrstuvwxyz", "AIzaSyGeminiStudioKeyExample123456789", "xai-abcdefgh1234", "nvapi-abcdefgh1234", "GEMINI_API_KEY=abc", "api_key: abc", "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----", &"a".repeat(64)] {
            assert!(looks_like_secret(s), "{s}");
        }
        for s in ["lafto_deadbeefcafebabe", "byo-gemini", "mobile_tester", "ed25519:wallet", "gemini-2.5-pro"] {
            assert!(!looks_like_secret(s), "{s}");
        }
        assert!(assert_no_local_llm_secrets(&json!({"handle": "sk-abcdefghijklmnopqrstuvwxyz123456"})).is_err());
    }

    #[test]
    fn economics_describe_the_ten_percent_cut() {
        let e = parse_economics(&json!({"epoch":"genesis-v1","current_fee_bps":1000,"steady_fee_bps":1000,"planned_steady_fee_bps":1000,"fee_denomination":"liquid_points_credit","settlement_model":"x","coordinator_handle":"@faddat","fee_recipient":{"handle":"@faddat","account":"faddat","payout_address":""}}));
        assert_eq!(e.current_fee_bps, 1000);
        assert_eq!(e.describe(), "10.00% of every verified proof's points → @faddat (faddat)");
        let old = parse_economics(&json!({"current_fee_bps": 0, "planned_steady_fee_bps": 500}));
        assert_eq!(old.coordinator_handle, "@faddat");
        assert!(old.describe().starts_with("0.00% now (waiver), 5.00% at steady state"));
        // Shape published by a hub built before the fee recipient and 10% schedule existed
        // (e.g. one still running with `--fee-bps 0`): no recipient, no steady fee.
        let deployed = parse_economics(&json!({"coordinator_handle":"@faddat","current_fee_bps":0,"epoch":"genesis-v1","fee_denomination":"liquid_points_credit","planned_steady_fee_bps":500,"settlement_model":"sha256-hash-chained-proof-of-useful-math"}));
        assert_eq!(deployed.fee_recipient, None);
        assert_eq!(deployed.describe(), "0.00% now (waiver), 5.00% at steady state → @faddat");
    }

    #[test]
    fn invite_parser_accepts_tickets_urls_and_deep_links() {
        let t = parse_invite(&format!("  {SAMPLE_TICKET}  ")).unwrap();
        assert_eq!(t, Invite::IrohTicket { ticket: SAMPLE_TICKET.into(), label: None });
        // Synthetic, endpoint-prefixed base32 of a typical ticket's length: never a real ticket.
        let ep = "endpointabcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwxyz234567";
        assert_eq!(parse_invite(ep).unwrap(), Invite::IrohTicket { ticket: ep.into(), label: None });
        assert_eq!(parse_invite("http://127.0.0.1:7420").unwrap(), Invite::HttpHub { hub_url: "http://127.0.0.1:7420".into(), iroh_ticket: None, label: None });
        assert_eq!(parse_invite("https://hub.example.test/swarm/").unwrap(), Invite::HttpHub { hub_url: "https://hub.example.test/swarm".into(), iroh_ticket: None, label: None });
        let invite = format!("leftafewthingsout://connect?hub={}&ticket={}&label={}", urlencoding("http://127.0.0.1:7420"), urlencoding(SAMPLE_TICKET), urlencoding("lab-hub"));
        let d = parse_invite(&invite).unwrap();
        assert_eq!(d, Invite::HttpHub { hub_url: "http://127.0.0.1:7420".into(), iroh_ticket: Some(SAMPLE_TICKET.into()), label: Some("lab-hub".into()) });
        assert_eq!(parse_invite("leftafewthingsout://connect?ticket=nodeabcdefghijklmnopqrstuvwxyz234567").unwrap(), Invite::IrohTicket { ticket: SAMPLE_TICKET.into(), label: None });
        assert_eq!(parse_invite("http://127.0.0.1:7420").unwrap(), Invite::HttpHub { hub_url: "http://127.0.0.1:7420".into(), iroh_ticket: None, label: None });
    }

    fn urlencoding(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    #[test]
    fn invite_parser_rejects_malformed_input_and_secrets() {
        for bad in ["", "   ", "node", "node!!!!not-base32!!!!", "ftp://127.0.0.1:7420", "http://", "leftafewthingsout://connect", "leftafewthingsout://join?hub=http://127.0.0.1:7420", "not-an-invite", "IROH_SECRET=deadbeef", "sk-abcdefghijklmnopqrstuvwxyz123456", "sk-ant-api03-abcdefghijklmnopqrstuvwxyz", "http://user:pw@127.0.0.1:7420", "http://127.0.0.1:7420/?api_key=sk-abcdefghijklmnopqrstuvwxyz123456", &format!("leftafewthingsout://connect?hub=http://127.0.0.1:7420&ticket={}", urlencoding("sk-abcdefghijklmnopqrstuvwxyz123456"))] {
            assert!(parse_invite(bad).is_err(), "{bad}");
        }
        assert!(parse_invite(&"a".repeat(64)).is_err());
    }

    #[test]
    fn health_summary_and_throughput_formatting() {
        let h = summarize_health(&json!({"ok": true, "peers_online": 3, "leases_issued": 12, "hits_count": 4, "peers": {"a": {}, "b": {}, "c": {}}}));
        assert_eq!(h, ClusterHealth { nodes_online: 3, leases_issued: 12, hits_count: 4, status_label: "healthy".into() });
        assert_eq!(summarize_health(&Value::Null).status_label, "unavailable");
        assert_eq!(summarize_health(&json!("nope")).status_label, "unavailable");
        assert_eq!(summarize_health(&json!({"ok": false, "peers_online": -2, "hits_count": "x"})), ClusterHealth::default().with_label("offline"));
        assert_eq!(summarize_health(&json!({"ok": true, "peers": {"phone": {}} })).nodes_online, 1);

        assert_eq!(format_throughput(0.0), "0 H/s");
        assert_eq!(format_throughput(42.0), "42 H/s");
        assert_eq!(format_throughput(12.5), "12.5 H/s");
        assert_eq!(format_throughput(1500.0), "1.5 kH/s");
        assert_eq!(format_throughput(2_500_000.0), "2.5 MH/s");
        assert_eq!(format_throughput(3_000_000_000.0), "3 GH/s");
        assert_eq!(format_throughput(f64::NAN), "0 H/s");
        assert_eq!(format_throughput(-10.0), "0 H/s");
    }

    #[test]
    fn disjoint_lanes_start_at_50b_and_differ_per_device() {
        let a = derive_disjoint_cursors("mobile-ios-abc123");
        let b = derive_disjoint_cursors("mobile-android-xyz789");
        assert!(a.0 >= 50_000_000_001);
        assert_eq!(a.0 & 1, 1);
        assert_ne!(a.1, b.1);
        assert_eq!(derive_disjoint_cursors("mobile-ios-abc123"), a);
    }

    #[test]
    fn work_lease_preserves_exact_bounds_and_hub_span_contract() {
        let valid = json!({"ok":true,"lease_id":1,"peer":"worker","task":"oeis-a085053",
            "start":60000000000u64,"end":60000001000u64,"span":1000});
        let lease=parse_work_lease(&valid,"worker","oeis-a085053",1).unwrap();
        assert_eq!(lease.start,"60000000000");
        assert_eq!(lease.end,"60000001000");
        let huge=9_007_199_254_740_993u128;
        let odd=json!({"ok":true,"lease_id":2,"peer":"worker","task":"oeis-a000215",
            "start":huge.to_string(),"end":(huge+1_000_000_000).to_string(),"span":500_000_000});
        let lease=parse_work_lease(&odd,"worker","oeis-a000215",u64::MAX).unwrap();
        assert_eq!(lease.start,huge.to_string());
        assert_eq!(lease.end,(huge+1_000_000_000).to_string());
        let mut long_peer=valid.clone();long_peer["peer"]=json!("é".repeat(64));
        assert!(parse_work_lease(&long_peer,&"é".repeat(70),"oeis-a085053",1000).is_some());
    }

    #[test]
    fn work_lease_rejects_missing_mismatched_or_rounded_assignments() {
        let valid=json!({"ok":true,"lease_id":1,"peer":"worker","task":"oeis-a085053",
            "start":60000000000u64,"end":60000001000u64,"span":1000});
        for (key,value) in [("ok",json!(false)),("lease_id",json!(0)),("lease_id",Value::Null),
            ("peer",json!("other")),("task",json!("other")),("span",json!(999)),
            ("start",json!("-1")),("start",json!("+1")),("start",json!("1e3")),
            ("start",json!(60_000_000_000.0)),("end",json!(59999999999u64)),
            ("end",Value::Null),("start",json!("9".repeat(40)))] {
            let mut bad=valid.clone();bad[key]=value;
            assert!(parse_work_lease(&bad,"worker","oeis-a085053",1000).is_none(),"{key}");
        }
        let even=json!({"ok":true,"lease_id":1,"peer":"worker","task":"oeis-a000215",
            "start":60000000000u64,"end":60000002000u64,"span":1000});
        assert!(parse_work_lease(&even,"worker","oeis-a000215",1000).is_none());
    }

    fn mock_hub(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url=format!("http://{}",listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server=std::thread::spawn(move || {
            let deadline=std::time::Instant::now()+Duration::from_secs(5);
            let mut requests=vec![];
            for reply in replies {
                let mut stream=loop {
                    match listener.accept() {
                        Ok((stream,_))=>break stream,
                        Err(error) if error.kind()==std::io::ErrorKind::WouldBlock => {
                            assert!(std::time::Instant::now()<deadline,"mock request timed out");
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(error)=>panic!("mock listener failed: {error}"),
                    }
                };
                // macOS may inherit O_NONBLOCK from the listening socket.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut request=Vec::new();
                loop {
                    let mut buf=[0u8;1024];let count=stream.read(&mut buf).unwrap();
                    assert!(count>0,"incomplete mock request");request.extend_from_slice(&buf[..count]);
                    assert!(request.len()<1024*1024);
                    if let Some(end)=request.windows(4).position(|w|w==b"\r\n\r\n") {
                        let header=std::str::from_utf8(&request[..end]).unwrap();
                        let len=header.lines().filter_map(|l|l.split_once(':')).find(|(k,_)|k.eq_ignore_ascii_case("content-length"))
                            .map(|(_,v)|v.trim().parse::<usize>().unwrap()).unwrap_or(0);
                        if request.len()>=end+4+len { requests.push(header.lines().next().unwrap().to_owned());break; }
                    }
                }
                if let Err(error)=stream.write_all(reply.as_bytes()) {
                    assert!(matches!(error.kind(),std::io::ErrorKind::BrokenPipe|std::io::ErrorKind::ConnectionReset),"mock write failed: {error}");
                }
            }
            requests
        });
        (url,server)
    }

    fn mock_json(status:u16,headers:&str,body:&str)->String {
        format!("HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n{headers}\r\n{body}",body.len())
    }

    #[tokio::test]
    async fn hub_transport_retries_a_transient_get_once() {
        let (url,server)=mock_hub(vec![mock_json(503,"",r#"{"error":"busy"}"#),mock_json(200,"",r#"{"ok":true}"#)]);
        let started=std::time::Instant::now();
        assert_eq!(fetch_health(&url).await.unwrap()["ok"],true);
        let requests=server.join().unwrap();
        assert_eq!(requests,vec!["GET /health HTTP/1.1","GET /health HTTP/1.1"]);
        println!("bounded hub read recovery: {:?}, exactly two GET attempts",started.elapsed());
    }

    #[tokio::test]
    async fn hub_transport_never_replays_mutations_or_overrides_retry_after() {
        let (url,server)=mock_hub(vec![mock_json(503,"",r#"{"error":"busy"}"#)]);
        assert_eq!(post_heartbeat(&url,&json!({"peer":"synthetic"})).await.unwrap_err(),"busy");
        assert_eq!(server.join().unwrap(),vec!["POST /heartbeat HTTP/1.1"]);
        let (url,server)=mock_hub(vec![mock_json(503,"Retry-After: 60\r\n",r#"{"error":"backoff"}"#)]);
        assert_eq!(fetch_health(&url).await.unwrap_err(),"backoff");
        assert_eq!(server.join().unwrap().len(),1);
    }

    #[tokio::test]
    async fn hub_transport_caps_bodies_and_refuses_redirects() {
        let (url,server)=mock_hub(vec![format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",MAX_HUB_RESPONSE_BYTES+1)]);
        assert_eq!(fetch_health(&url).await.unwrap_err(),"Hub response exceeds 4 MiB");
        server.join().unwrap();
        // No Content-Length: the streaming limit must still stop the body.
        let size=MAX_HUB_RESPONSE_BYTES+1;
        let chunked=format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{size:x}\r\n{}\r\n0\r\n\r\n","x".repeat(size));
        let (url,server)=mock_hub(vec![chunked]);
        assert_eq!(fetch_health(&url).await.unwrap_err(),"Hub response exceeds 4 MiB");
        server.join().unwrap();
        // A redirect to another path must not trigger a second request, even on loopback.
        let (url,server)=mock_hub(vec![mock_json(307,"Location: /elsewhere\r\n",r#"{"error":"redirected"}"#)]);
        assert_eq!(fetch_health(&url).await.unwrap_err(),"redirected");
        assert_eq!(server.join().unwrap().len(),1);
    }

    #[test]
    fn hub_base_rejects_ambiguous_path_composition() {
        for bad in ["https://example.test/?ticket=abc","https://example.test/#fragment"] {
            assert!(PublicNodeClient::new(bad).is_err());
        }
        assert_eq!(PublicNodeClient::new("https://example.test/prefix/").unwrap().base(),"https://example.test/prefix");
    }

    #[test]
    fn combined_secret_scan_matches_individual_patterns() {
        let original: Vec<_> = SECRET_PATTERNS.iter().map(|pattern| Regex::new(pattern).unwrap()).collect();
        let mut fixtures=vec!["".to_owned(),"import Mathlib\ntheorem example : True := by trivial".to_owned(),
            "sk-synthetic01234567890123456789".to_owned(),"sk-ant-synthetic0123456789".to_owned(),
            "api_key: synthetic".to_owned(),"IROH_SECRET".to_owned(),"xai-synthetic0123456789".to_owned(),
            "nvapi-synthetic0123456789".to_owned(),"AIzaSynthetic01234567890123456789".to_owned(),
            "AKIAABCDEFGHIJKLMNOP".to_owned(),"GEMINI_API_KEY".to_owned(),"a".repeat(64),
            concat!("BEGIN OPENSSH ", "PRIVATE KEY").to_owned(),"BEGIN ENCRYPTED PRIVATE KEY".to_owned(),
            "model-ed25519-wallet".to_owned(),"lafto_synthetic".to_owned()];
        for text in fixtures.clone() {
            fixtures.push(format!("prefix {text} suffix"));
            fixtures.push(format!("α{text}β"));
            fixtures.push(json!({"lean_code":text}).to_string());
        }
        fixtures.push("-- harmless synthetic proof comment\n".repeat(7500));
        for text in fixtures {
            assert_eq!(looks_like_secret(&text),original.iter().any(|pattern|pattern.is_match(&text)));
        }
        let payload=json!({"lean_code":"import Mathlib\ntheorem example : True := by trivial","model":"byo"});
        assert_eq!(encode_hub_body(&payload).unwrap(),serde_json::to_vec(&payload).unwrap());
    }

    #[test]
    #[ignore = "bounded local microbenchmark; no network or model calls"]
    fn profile_hub_body_encoding() {
        use std::{hint::black_box,time::Instant};
        let original: Vec<_> = SECRET_PATTERNS.iter().map(|pattern| Regex::new(pattern).unwrap()).collect();
        let payload=json!({"lean_code":"-- harmless synthetic proof comment\n".repeat(6000),"model":"byo","node_id":"synthetic"});
        assert!(!looks_like_secret(&payload.to_string()));
        let iterations=100;
        let before=Instant::now();let mut old_bytes=0;
        for _ in 0..iterations {
            // Previous public submit guard, transport guard, and HTTP JSON encoding.
            for _ in 0..2 {let text=black_box(&payload).to_string();assert!(!original.iter().any(|p|p.is_match(black_box(&text))));}
            old_bytes+=black_box(serde_json::to_vec(black_box(&payload)).unwrap()).len();
        }
        let old=before.elapsed();let after=Instant::now();let mut new_bytes=0;
        for _ in 0..iterations {new_bytes+=black_box(encode_hub_body(black_box(&payload)).unwrap()).len();}
        let new=after.elapsed();assert_eq!(old_bytes,new_bytes);
        println!("hub payload encoding, {iterations} synthetic large proofs: original={old:?}, combined={new:?}, speedup={:.2}x",old.as_secs_f64()/new.as_secs_f64());
    }

    #[test]
    fn public_lease_checks_recipient_deadline_and_statement_url() {
        let creds=PublicNodeCredentials {node_id:"pub_synthetic".into(),node_token:"lafto_synthetic".into(),handle:"fixture".into(),payout_address:None};
        let body=json!({"ok":true,"node_id":"pub_synthetic","handle":"fixture",
            "problem":{"id":"Exercise.basic","liquid_points":46,"code_lines":8},
            "statement_raw_url":"https://example.test/statements/Exercise.basic.lean",
            "ttl_sec":900,"expires_at":1900,"economics":{"current_fee_bps":1000}});
        let lease=parse_public_lease(&body,&creds,900,1000).unwrap();
        assert_eq!(lease.problem_id,"Exercise.basic");assert_eq!(lease.expires_at,1900);
        assert_eq!(lease.economics.current_fee_bps,1000);
        for (key,value) in [("ok",json!(false)),("node_id",json!("pub_other")),
            ("expires_at",json!(1000)),("expires_at",Value::Null),("ttl_sec",json!(1)),
            ("statement_raw_url",json!("file:///tmp/statement.lean")),
            ("statement_raw_url",json!("https://user:fixture@example.test/statement.lean"))] {
            let mut invalid=body.clone();invalid[key]=value;
            assert!(parse_public_lease(&invalid,&creds,900,1000).is_err(),"{key}");
        }
        for id in ["", "x", "../Exercise", "Exercise/root", "Exercise\nroot"] {
            let mut invalid=body.clone();invalid["problem"]["id"]=json!(id);
            assert!(parse_public_lease(&invalid,&creds,900,1000).is_err());
        }
        let mut clamped=body.clone();clamped["ttl_sec"]=json!(3600);clamped["expires_at"]=json!(4600);
        assert_eq!(parse_public_lease(&clamped,&creds,u64::MAX,1000).unwrap().ttl_sec,3600);
    }

fn reference_validate_candidate_lean(lean_code: &str) -> Result<(), String> {
    let trimmed = lean_code.trim();
    if trimmed.chars().count() < MIN_LEAN_CHARS {
        return Err("empty_or_too_short_lean_code".into());
    }
    if lean_code.len() > MAX_LEAN_BYTES {
        return Err("lean_code_exceeds_256kib".into());
    }
    let word = |w: &str| lean_code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|t| t == w);
    if word("sorry") {
        return Err("forbidden_sorry".into());
    }
    if word("admit") {
        return Err("forbidden_admit".into());
    }
    if lean_code.lines().any(|l| l.trim_start().starts_with("axiom ")) {
        return Err("forbidden_axiom".into());
    }
    if word("native_decide") {
        return Err("forbidden_native_decide".into());
    }
    if lean_code.lines().any(|l| l.trim_start().starts_with("#eval")) {
        return Err("forbidden_eval".into());
    }
    Ok(())
}

    #[test]
    fn single_pass_lean_gate_preserves_error_priority_and_token_boundaries() {
        let parts=["trivial","sorry","admit","native_decide","sorry_value","value_admit",
            "native_decide_value","\n axiom test : True","\n #eval 1","\n#evaluation",
            "αsorryβ","\naxiom\ttest : True","\r\n  #eval 1","-- safe comment"];
        for left in parts {for right in parts {
            let code=format!("import Mathlib\ntheorem fixture : True := by {left}\n{right}");
            assert_eq!(validate_candidate_lean(&code),reference_validate_candidate_lean(&code));
        }}
        for code in [" ".repeat(MAX_LEAN_BYTES+1),"x".repeat(MAX_LEAN_BYTES+1),"é".repeat(15),"é".repeat(16)] {
            assert_eq!(validate_candidate_lean(&code),reference_validate_candidate_lean(&code));
        }
    }

    #[test]
    #[ignore = "bounded synthetic text-validation microbenchmark"]
    fn profile_lean_gate_scans() {
        use std::{hint::black_box,time::Instant};
        let code=format!("{}import Mathlib\ntheorem fixture : True := by trivial\n","-- harmless synthetic proof comment\n".repeat(6000));
        assert_eq!(validate_candidate_lean(&code),reference_validate_candidate_lean(&code));
        let rounds=100;
        let started=Instant::now();
        for _ in 0..rounds {black_box(reference_validate_candidate_lean(black_box(&code))).unwrap();}
        let old=started.elapsed();let started=Instant::now();
        for _ in 0..rounds {black_box(validate_candidate_lean(black_box(&code))).unwrap();}
        let new=started.elapsed();
        println!("Lean gate, {rounds} synthetic large proofs: original={old:?}, single-pass={new:?}, speedup={:.2}x",old.as_secs_f64()/new.as_secs_f64());
    }

    #[test]
    fn mobile_resource_policy_pauses_and_resumes_on_thermal_battery_and_metered() {
        let policy = MobileResourcePolicy::default();
        let desktop = DeviceResourceState::default();
        assert!(!policy.should_pause_compute(&desktop));
        assert!(!policy.should_pause_network(&desktop));
        assert_eq!(policy.gate_status(&desktop).status_label, "active");

        // Running on battery pauses when allow_on_battery is false.
        let on_battery = DeviceResourceState {
            on_battery: true,
            battery_pct: Some(80),
            thermal_level: ThermalLevel::Nominal,
            metered_network: false,
        };
        assert!(policy.should_pause_compute(&on_battery));
        assert_eq!(policy.compute_pause_reason(&on_battery), Some(ComputePauseReason::OnBattery));

        // Allowing battery resumes when charge is at or above min_battery_pct.
        let battery_ok_policy = MobileResourcePolicy {
            allow_on_battery: true,
            min_battery_pct: 30,
            ..Default::default()
        };
        assert!(!battery_ok_policy.should_pause_compute(&on_battery));

        // Low battery pauses even when allow_on_battery is enabled.
        let low_battery = DeviceResourceState {
            on_battery: true,
            battery_pct: Some(20),
            thermal_level: ThermalLevel::Fair,
            metered_network: false,
        };
        assert!(battery_ok_policy.should_pause_compute(&low_battery));
        assert_eq!(
            battery_ok_policy.compute_pause_reason(&low_battery),
            Some(ComputePauseReason::LowBattery { current_pct: 20, min_pct: 30 })
        );

        // Thermal throttling pauses and takes precedence over battery conditions.
        let hot_and_low = DeviceResourceState {
            on_battery: true,
            battery_pct: Some(10),
            thermal_level: ThermalLevel::Serious,
            metered_network: true,
        };
        assert_eq!(
            policy.compute_pause_reason(&hot_and_low),
            Some(ComputePauseReason::ThermalThrottling {
                current: ThermalLevel::Serious,
                max_allowed: ThermalLevel::Fair,
            })
        );
        assert!(policy.should_pause_network(&hot_and_low));

        // Explicit override resumes both compute and metered network.
        let overridden = MobileResourcePolicy { override_pause: true, ..policy.clone() };
        assert!(!overridden.should_pause_compute(&hot_and_low));
        assert!(!overridden.should_pause_network(&hot_and_low));
        let status = overridden.gate_status(&hot_and_low);
        assert!(!status.compute_paused);
        assert!(!status.network_paused);
        assert!(status.overridden);
        assert_eq!(status.status_label, "active (override)");
    }

    #[tokio::test]
    async fn compute_guard_gates_health_summary_and_swarm_leases() {
        let guard = ComputeGuard::new(MobileResourcePolicy::default());
        let healthy = json!({"ok": true, "peers_online": 2, "leases_issued": 5, "hits_count": 1});
        assert_eq!(summarize_health_with_guard(&healthy, &guard).status_label, "healthy");

        // Thermal throttle switches health label to paused and blocks leases without hitting network.
        guard.update_device_state(DeviceResourceState {
            on_battery: false,
            battery_pct: Some(90),
            thermal_level: ThermalLevel::Critical,
            metered_network: false,
        });
        let paused_health = summarize_health_with_guard(&healthy, &guard);
        assert!(paused_health.status_label.starts_with("paused (thermal throttling"));
        let err = lease_work_block_gated("http://127.0.0.1:9", "worker", "oeis-a085053", 1000, &guard, None)
            .await
            .unwrap_err();
        assert!(err.contains("thermal throttling"), "{err}");

        let creds = PublicNodeCredentials {
            node_id: "pub_synthetic".into(),
            node_token: "lafto_synthetic".into(),
            handle: "fixture".into(),
            payout_address: None,
        };
        let client = PublicNodeClient::new("http://127.0.0.1:9").unwrap();
        let lease_err = client.lease_gated(&creds, None, &guard, None).await.unwrap_err();
        assert!(lease_err.contains("thermal throttling"), "{lease_err}");

        // Offline hub stays offline rather than being masked as paused.
        let offline = json!({"ok": false});
        assert_eq!(summarize_health_with_guard(&offline, &guard).status_label, "offline");

        // Explicit override clears the pause status immediately.
        guard.set_override(true);
        assert!(!guard.should_pause_compute());
        assert_eq!(summarize_health_with_guard(&healthy, &guard).status_label, "healthy");

        // Cooling down and removing override keeps compute active.
        guard.set_override(false);
        guard.update_device_state(DeviceResourceState {
            on_battery: false,
            battery_pct: Some(90),
            thermal_level: ThermalLevel::Nominal,
            metered_network: false,
        });
        assert!(!guard.should_pause_compute());
        assert_eq!(summarize_health_with_guard(&healthy, &guard).status_label, "healthy");
    }

    #[tokio::test]
    async fn cancelled_token_aborts_swarm_requests_immediately() {
        let root = CancellationToken::new();
        let child = root.child_token();
        root.cancel();
        assert!(child.is_cancelled());

        let err = fetch_health_cancellable("http://127.0.0.1:9", &child).await.unwrap_err();
        assert_eq!(err, "Hub request cancelled");

        let hb_err = post_heartbeat_cancellable("http://127.0.0.1:9", &json!({"peer": "synthetic"}), &child)
            .await
            .unwrap_err();
        assert_eq!(hb_err, "Hub request cancelled");

        assert!(lease_work_block_cancellable("http://127.0.0.1:9", "worker", "oeis-a085053", 1000, &child).await.is_none());
        assert!(!report_hit_cancellable("http://127.0.0.1:9", "worker", &json!({"problem_id": "test"}), &child).await);
    }

    impl ClusterHealth {
        fn with_label(mut self, l: &str) -> Self {
            self.status_label = l.into();
            self
        }
    }
}
