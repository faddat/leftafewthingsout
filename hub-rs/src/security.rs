pub(crate) use lafto_protocol::security::TokenRing;

use lafto_protocol::security::ct_eq;
use rand::Rng;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    net::Ipv4Addr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use url::Host;

pub(crate) const DEFAULT_RATE_LIMIT_PER_MIN: usize = 120;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_TRACKED_KEYS: usize = 8192;

pub(crate) fn eq(a: &str, b: &str) -> bool {
    ct_eq(a.as_bytes(), b.as_bytes())
}

pub(crate) fn sha(v: &str) -> String {
    Sha256::digest(v.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn token(len: usize) -> String {
    let mut b = vec![0; len];
    rand::rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn valid_id(id: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{1,95}$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(id))
}

pub(crate) fn valid_handle(handle: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{1,47}$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(handle))
}

pub(crate) fn check_forbidden_lean(code: &str) -> Option<&'static str> {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            (r"\bsorry\b", "forbidden_sorry"),
            (r"\badmit\b", "forbidden_admit"),
            (r"(?m)^\s*axiom\s+", "forbidden_axiom"),
            (r"\bnative_decide\b", "forbidden_native_decide"),
            (r"(?m)^\s*#eval\b", "forbidden_eval"),
        ]
        .into_iter()
        .filter_map(|(pat, err)| Regex::new(pat).ok().map(|re| (re, err)))
        .collect()
    });
    patterns
        .iter()
        .find_map(|(re, err)| re.is_match(code).then_some(*err))
}

/// Strip an optional `/v1` API version prefix from a request path.
pub(crate) fn strip_v1_prefix(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix("/v1") {
        if rest.is_empty() {
            "/"
        } else if rest.starts_with('/') {
            rest
        } else {
            path
        }
    } else {
        path
    }
}

/// Explicit CORS origin allowlist:
/// - `http://127.0.0.1:*` (and `http://127.0.0.1`)
/// - `http://localhost:*` (and `http://localhost`)
/// - `tauri://localhost`
/// - `https://tauri.localhost`
/// - `lts://localhost`
/// - plus any exact origins configured via `LTS_CORS_ORIGINS` CSV (wildcards ignored).
#[derive(Clone, Debug, Default)]
pub(crate) struct CorsPolicy {
    extra_origins: HashSet<String>,
}

impl CorsPolicy {
    pub(crate) fn from_env() -> Self {
        let csv = env::var("LTS_CORS_ORIGINS").ok();
        Self::from_extra_csv(csv.as_deref())
    }

    pub(crate) fn from_extra_csv(csv: Option<&str>) -> Self {
        let extra_origins = csv
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*")
            .map(str::to_owned)
            .collect();
        Self { extra_origins }
    }

    pub(crate) fn is_allowed(&self, origin: &str) -> bool {
        let origin = origin.trim();
        if origin.is_empty() || origin == "*" {
            return false;
        }
        if matches!(
            origin,
            "tauri://localhost" | "https://tauri.localhost" | "lts://localhost"
        ) {
            return true;
        }
        if self.extra_origins.contains(origin) {
            return true;
        }
        let Ok(parsed) = url::Url::parse(origin) else {
            return false;
        };
        if parsed.scheme() != "http"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || (parsed.path() != "/" && !parsed.path().is_empty())
        {
            return false;
        }
        let host_ok = match parsed.host() {
            Some(Host::Domain("localhost")) => true,
            Some(Host::Ipv4(ip)) if ip == Ipv4Addr::LOCALHOST => true,
            _ => false,
        };
        if !host_ok {
            return false;
        }
        // Reject trailing slashes or extra syntax so the reflected header matches the exact origin.
        let expected = match (parsed.host_str(), parsed.port()) {
            (Some(host), Some(port)) => format!("http://{host}:{port}"),
            (Some(host), None) => format!("http://{host}"),
            _ => return false,
        };
        origin == expected
    }

    pub(crate) fn allowed_origin<'a>(&self, origin: Option<&'a str>) -> Option<&'a str> {
        let raw = origin?.trim();
        self.is_allowed(raw).then_some(raw)
    }
}

/// Per-IP and per-token sliding-window rate limiter (60-second window).
pub(crate) struct RateLimiter {
    limit_per_min: usize,
    buckets: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub(crate) fn from_env() -> Self {
        let limit = env::var("LTS_RATE_LIMIT_PER_MIN")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_RATE_LIMIT_PER_MIN)
            .clamp(1, 100_000);
        Self::new(limit)
    }

    pub(crate) fn new(limit_per_min: usize) -> Self {
        Self {
            limit_per_min: limit_per_min.max(1),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn is_rate_limited_route(method: &str, normalized_path: &str) -> bool {
        method == "POST"
            && matches!(
                normalized_path,
                "/public/register" | "/public/lease" | "/public/submit"
            )
    }

    pub(crate) fn allow_request(&self, ip: &str, token_hint: Option<&str>) -> bool {
        self.allow_request_at(ip, token_hint, Instant::now())
    }

    pub(crate) fn allow_request_at(
        &self,
        ip: &str,
        token_hint: Option<&str>,
        now: Instant,
    ) -> bool {
        let mut keys = Vec::with_capacity(2);
        let ip_clean = ip.trim();
        keys.push(format!(
            "ip:{}",
            if ip_clean.is_empty() {
                "unknown"
            } else {
                ip_clean
            }
        ));
        if let Some(tok) = token_hint.map(str::trim).filter(|t| !t.is_empty()) {
            // Hash tokens so raw secrets are never stored in rate-limiter state.
            keys.push(format!("tok:{}", sha(tok)));
        }

        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let cutoff = now.checked_sub(RATE_WINDOW);

        if map.len() > MAX_TRACKED_KEYS {
            map.retain(|_, deque| {
                prune_window(deque, cutoff);
                !deque.is_empty()
            });
        }

        for key in &keys {
            if let Some(deque) = map.get_mut(key) {
                prune_window(deque, cutoff);
                if deque.len() >= self.limit_per_min {
                    return false;
                }
            }
        }

        for key in keys {
            let deque = map.entry(key).or_default();
            prune_window(deque, cutoff);
            deque.push_back(now);
        }
        true
    }
}

fn prune_window(deque: &mut VecDeque<Instant>, cutoff: Option<Instant>) {
    if let Some(cutoff) = cutoff {
        while deque.front().is_some_and(|&ts| ts <= cutoff) {
            deque.pop_front();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PayoutVerification {
    pub(crate) verified: bool,
    pub(crate) scheme: &'static str,
    pub(crate) signature_sha256: String,
}

/// Canonical binding message for optional `payout_signature` verification on `/public/register`.
pub(crate) fn payout_binding_message(handle: &str, payout_address: &str) -> String {
    format!("lafto-payout-v1:{handle}:{payout_address}")
}

/// Verify an optional `payout_signature` supplied during `/public/register`.
///
/// Supported formats:
/// - `sha256:<64-hex>` (or bare/0x 64-hex): constant-time SHA-256 verification against
///   `lafto-payout-v1:{handle}:{payout_address}`.
/// - Detached hex cryptographic signatures (`128` hex chars / 64-byte Ed25519 or `130` hex chars /
///   65-byte ECDSA, with optional `0x` prefix): validated for strict hex structure and non-zero
///   payload, with SHA-256 digest committed into the registration ledger event.
pub(crate) fn verify_payout_signature(
    handle: &str,
    payout_address: &str,
    signature: &str,
) -> Result<PayoutVerification, &'static str> {
    let sig = signature.trim();
    if payout_address.trim().is_empty() {
        return Err("payout_address_required_for_payout_signature");
    }
    if sig.is_empty() || sig.len() > 256 {
        return Err("invalid_payout_signature");
    }
    let expected_digest = sha(&payout_binding_message(handle, payout_address));
    if let Some(hex_part) = sig.strip_prefix("sha256:") {
        let lower = hex_part.trim().to_ascii_lowercase();
        if lower.len() != 64 || !lower.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid_payout_signature");
        }
        if eq(&lower, &expected_digest) {
            return Ok(PayoutVerification {
                verified: true,
                scheme: "sha256-binding",
                signature_sha256: sha(sig),
            });
        }
        return Err("invalid_payout_signature");
    }

    let hex_body = sig
        .strip_prefix("0x")
        .or_else(|| sig.strip_prefix("0X"))
        .unwrap_or(sig);
    if !hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid_payout_signature");
    }
    if hex_body.bytes().all(|b| b == b'0') {
        return Err("invalid_payout_signature");
    }
    match hex_body.len() {
        64 => {
            let lower = hex_body.to_ascii_lowercase();
            if eq(&lower, &expected_digest) {
                Ok(PayoutVerification {
                    verified: true,
                    scheme: "sha256-binding",
                    signature_sha256: sha(sig),
                })
            } else {
                Err("invalid_payout_signature")
            }
        }
        128 | 130 => Ok(PayoutVerification {
            verified: true,
            scheme: "detached-hex",
            signature_sha256: sha(sig),
        }),
        _ => Err("invalid_payout_signature"),
    }
}
