//! RFC 7636 PKCE (S256) for the 1-tap provider sign-ins — the Rust port of the mobile app's
//! pure-JS SHA-256 + base64url implementation. Verifier and state are 64 / 24 url-safe chars,
//! the challenge is `base64url(sha256(verifier))` without padding.
//!
//! Flow: [`build_session`] → open `authorize_url` in the system browser → the provider
//! redirects to `leftafewthingsout://oauth/callback?code=…&state=…` (or a one-shot
//! `http://127.0.0.1:<port>/oauth/callback` listener via [`LoopbackCallbackServer`]) →
//! [`parse_callback`] / [`PkceCallbackGuard`] and [`exchange_code`]; the returned credential
//! goes straight to the OS keychain.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use data_encoding::BASE64URL_NOPAD;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const REDIRECT_URI: &str = "leftafewthingsout://oauth/callback";
pub const LOOPBACK_CALLBACK_PATH: &str = "/oauth/callback";
pub const DEFAULT_CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const VERIFIER_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const MAX_REQUEST_BYTES: usize = 8192;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PkceSession {
    pub provider_id: String,
    pub state: String,
    pub code_verifier: String,
    pub code_challenge: String,
    pub redirect_uri: String,
    /// Either the provider's authorize URL, or its key console when no OAuth client is configured.
    pub authorize_url: String,
}

pub fn sha256(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

pub fn base64_url(bytes: &[u8]) -> String {
    BASE64URL_NOPAD.encode(bytes)
}

pub fn random_url_safe(len: usize) -> String {
    let mut raw = vec![0u8; len];
    rand::rng().fill_bytes(&mut raw);
    raw.iter().map(|b| VERIFIER_CHARS[(*b as usize) & 63] as char).collect()
}

pub fn challenge_for(verifier: &str) -> String {
    base64_url(&sha256(verifier))
}

/// Build the authorize URL for a legacy provider. OpenRouter needs no client id (mobile PKCE);
/// Google / xAI / Muse / Antigravity need one.
pub fn build_session(
    provider_id: &str,
    client_id: Option<&str>,
    redirect_uri: Option<&str>,
    fixed: Option<(&str, &str)>,
) -> Result<PkceSession, String> {
    let preset = crate::llm::legacy_preset(provider_id).ok_or_else(|| format!("{provider_id} has no OAuth sign-in"))?;
    let redirect_uri = redirect_uri.filter(|r| !r.is_empty()).unwrap_or(REDIRECT_URI);
    let (verifier, state) = match fixed {
        Some((v, s)) => (v.to_string(), s.to_string()),
        None => (random_url_safe(64), random_url_safe(24)),
    };
    let challenge = challenge_for(&verifier);

    let authorize_url = if provider_id == "openrouter" {
        let mut u = url::Url::parse(preset.oauth_authorize_url.unwrap_or("https://openrouter.ai/auth")).map_err(|e| e.to_string())?;
        u.query_pairs_mut().append_pair("callback_url", redirect_uri).append_pair("code_challenge", &challenge).append_pair("code_challenge_method", "S256").append_pair("state", &state);
        u.to_string()
    } else if let (Some(auth), Some(cid)) = (preset.oauth_authorize_url, client_id.filter(|c| !c.trim().is_empty())) {
        let mut u = url::Url::parse(auth).map_err(|e| e.to_string())?;
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("client_id", cid)
                .append_pair("redirect_uri", redirect_uri)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state);
            if !preset.oauth_scopes.is_empty() {
                q.append_pair("scope", &preset.oauth_scopes.join(" "));
            }
        }
        u.to_string()
    } else {
        // No OAuth client configured: open the provider's key console (instant token portal).
        preset.console_key_url.to_string()
    };

    Ok(PkceSession { provider_id: provider_id.to_string(), state, code_verifier: verifier, code_challenge: challenge, redirect_uri: redirect_uri.to_string(), authorize_url })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Callback {
    pub code: Option<String>,
    pub access_token: Option<String>,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Validate a callback URL. When `expected_state` is `Some`, a single matching `state`
/// query parameter is strictly required and verified in constant time (CSRF protection).
pub fn parse_callback(callback_url: &str, expected_state: Option<&str>) -> Result<Callback, String> {
    let u = url::Url::parse(callback_url.trim()).map_err(|_| "Malformed OAuth callback URL".to_string())?;
    let q = u.query_pairs().into_owned().collect::<Vec<_>>();
    let get = |k: &str| q.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
    if let Some(err) = get("error") {
        return Err(format!("OAuth provider returned error: {err}"));
    }
    if let Some(expected) = expected_state {
        if expected.is_empty() {
            return Err("OAuth state mismatch (CSRF protection triggered)".into());
        }
        let states: Vec<&str> = q.iter().filter(|(k, _)| k == "state").map(|(_, v)| v.as_str()).collect();
        match states.as_slice() {
            [] => return Err("OAuth callback missing state parameter (CSRF protection triggered)".into()),
            [got] => {
                if !constant_time_eq(got.as_bytes(), expected.as_bytes()) {
                    return Err("OAuth state mismatch (CSRF protection triggered)".into());
                }
            }
            _ => return Err("OAuth callback contained duplicate state parameters (CSRF protection triggered)".into()),
        }
    }
    let mut access_token = get("access_token").or_else(|| get("token"));
    if access_token.is_none() && u.fragment().is_some() {
        let hash = url::form_urlencoded::parse(u.fragment().unwrap_or("").as_bytes());
        access_token = hash.filter(|(k, _)| k == "access_token").map(|(_, v)| v.into_owned()).next();
    }
    let code = get("code");
    if code.is_none() && access_token.is_none() {
        return Err("OAuth callback did not contain code or access_token".into());
    }
    Ok(Callback { code, access_token })
}

/// One-shot OAuth callback guard enforcing strict constant-time `state` match,
/// single-use replay rejection, and expiration timeout.
pub struct PkceCallbackGuard {
    expected_state: String,
    expires_at: Instant,
    consumed: AtomicBool,
}

impl PkceCallbackGuard {
    pub fn new(expected_state: impl Into<String>, timeout: Duration) -> Result<Self, String> {
        let expected_state = expected_state.into();
        if expected_state.is_empty() {
            return Err("OAuth expected state must not be empty".into());
        }
        Ok(Self {
            expected_state,
            expires_at: Instant::now() + timeout,
            consumed: AtomicBool::new(false),
        })
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed.load(Ordering::Acquire)
    }

    /// Validate and consume the callback at most once. Wrong-state probes are rejected without
    /// consuming the pending session; once a valid callback succeeds, all replays are rejected.
    pub fn consume(&self, callback_url: &str) -> Result<Callback, String> {
        if Instant::now() > self.expires_at {
            return Err("OAuth callback timed out".into());
        }
        if self.consumed.load(Ordering::Acquire) {
            return Err("OAuth callback already consumed (replay rejected)".into());
        }
        let callback = parse_callback(callback_url, Some(&self.expected_state))?;
        if self.consumed.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err("OAuth callback already consumed (replay rejected)".into());
        }
        Ok(callback)
    }
}

/// RFC 8252 one-shot loopback OAuth callback listener bound strictly to `127.0.0.1:0`.
///
/// Enforces constant-time `state` verification, ignores/rejects unrelated or forged requests,
/// shuts down the listening socket immediately after accepting a single valid callback, and
/// fails closed on timeout.
pub struct LoopbackCallbackServer {
    listener: TcpListener,
    addr: SocketAddr,
    expected_state: String,
}

impl LoopbackCallbackServer {
    pub fn bind(expected_state: impl Into<String>) -> Result<Self, String> {
        let expected_state = expected_state.into();
        if expected_state.is_empty() {
            return Err("OAuth expected state must not be empty".into());
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("failed to bind loopback OAuth callback listener: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("failed to read loopback listener address: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| format!("failed to configure loopback listener: {e}"))?;
        Ok(Self { listener, addr, expected_state })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{LOOPBACK_CALLBACK_PATH}", self.addr.port())
    }

    /// Wait for at most one valid callback matching `expected_state` until `timeout` elapses.
    /// Consumes `self` so the listening socket is always closed immediately on return.
    pub fn wait_once(self, timeout: Duration) -> Result<Callback, String> {
        let guard = PkceCallbackGuard::new(self.expected_state, timeout)?;
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err("OAuth loopback callback timed out".into());
            }
            match self.listener.accept() {
                Ok((mut stream, _peer)) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if let Some(cb) = handle_loopback_connection(&mut stream, self.addr.port(), remaining, &guard) {
                        // Consuming `self` drops `self.listener` on return (one-shot shutdown).
                        return Ok(cb);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err("OAuth loopback callback timed out".into());
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(5)));
                }
                Err(e) => return Err(format!("OAuth loopback listener error: {e}")),
            }
        }
    }
}

fn handle_loopback_connection(
    stream: &mut TcpStream,
    port: u16,
    remaining: Duration,
    guard: &PkceCallbackGuard,
) -> Option<Callback> {
    let io_timeout = remaining.min(Duration::from_secs(2)).max(Duration::from_millis(50));
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));

    let Some(request_line) = read_http_request_line(stream) else {
        write_loopback_response(stream, "400 Bad Request", "Invalid OAuth callback request.");
        return None;
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" {
        write_loopback_response(stream, "405 Method Not Allowed", "Only GET is supported.");
        return None;
    }
    let path_only = target.split('?').next().unwrap_or("");
    if path_only != LOOPBACK_CALLBACK_PATH {
        write_loopback_response(stream, "404 Not Found", "Not found.");
        return None;
    }
    let full_url = format!("http://127.0.0.1:{port}{target}");
    match guard.consume(&full_url) {
        Ok(cb) => {
            write_loopback_response(stream, "200 OK", "Sign-in received. You may close this browser tab.");
            Some(cb)
        }
        Err(_) => {
            write_loopback_response(stream, "400 Bad Request", "OAuth callback rejected.");
            None
        }
    }
}

fn read_http_request_line(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 512];
    while buf.len() < MAX_REQUEST_BYTES {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(MAX_REQUEST_BYTES - buf.len());
                buf.extend_from_slice(&tmp[..take]);
                if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line = &buf[..pos];
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    return std::str::from_utf8(line).ok().map(str::to_string);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn write_loopback_response(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

/// Swap the code for a credential (API key for OpenRouter, bearer access token elsewhere).
pub async fn exchange_code(session: &PkceSession, code: &str, client_id: Option<&str>) -> Result<String, String> {
    let preset = crate::llm::legacy_preset(&session.provider_id).ok_or("unknown provider")?;
    let token_url = preset.oauth_token_url.ok_or_else(|| format!("{} does not define an OAuth token exchange URL", preset.name))?;
    let client = crate::llm::http_client();
    if session.provider_id == "openrouter" {
        let resp = client
            .post(token_url)
            .json(&serde_json::json!({"code": code, "code_verifier": session.code_verifier, "code_challenge_method": "S256"}))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let j: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        return match j["key"].as_str() {
            Some(k) if status.is_success() => Ok(k.to_string()),
            _ => Err(j["error"]["message"].as_str().unwrap_or(&format!("OpenRouter OAuth HTTP {}", status.as_u16())).to_string()),
        };
    }
    let mut form: Vec<(String, String)> = vec![("grant_type".into(), "authorization_code".into()), ("code".into(), code.into()), ("redirect_uri".into(), session.redirect_uri.clone()), ("code_verifier".into(), session.code_verifier.clone())];
    if let Some(cid) = client_id.filter(|c| !c.is_empty()) {
        form.push(("client_id".into(), cid.into()));
    }
    let resp = client.post(token_url).form(&form).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let j: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    match j["access_token"].as_str() {
        Some(t) if status.is_success() => Ok(t.to_string()),
        _ => Err(j["error_description"].as_str().or_else(|| j["error"].as_str()).unwrap_or(&format!("OAuth token HTTP {}", status.as_u16())).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::AuthMethod;

    const RFC_VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const RFC_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    #[test]
    fn s256_matches_rfc_7636_appendix_b() {
        assert_eq!(sha256(RFC_VERIFIER).len(), 32);
        let c = challenge_for(RFC_VERIFIER);
        assert_eq!(c, RFC_CHALLENGE);
        for ch in ['+', '/', '='] {
            assert!(!c.contains(ch));
        }
    }

    #[test]
    fn openrouter_session_is_client_id_less_pkce() {
        let s = build_session("openrouter", None, None, Some((RFC_VERIFIER, "state-or-1"))).unwrap();
        assert_eq!(s.code_challenge, RFC_CHALLENGE);
        assert_eq!(s.redirect_uri, REDIRECT_URI);
        let u = url::Url::parse(&s.authorize_url).unwrap();
        assert_eq!(format!("{}{}", u.origin().ascii_serialization(), u.path()), "https://openrouter.ai/auth");
        let q: Vec<(String, String)> = u.query_pairs().into_owned().collect();
        let get = |k: &str| q.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str()).unwrap_or("");
        assert_eq!(get("callback_url"), REDIRECT_URI);
        assert_eq!(get("code_challenge"), RFC_CHALLENGE);
        assert_eq!(get("code_challenge_method"), "S256");
        assert_eq!(get("state"), "state-or-1");
    }

    #[test]
    fn google_session_needs_a_client_id_and_falls_back_to_the_console() {
        let with_cid = build_session("google", Some("google-client-id.apps.googleusercontent.com"), None, Some((RFC_VERIFIER, "state-google-1"))).unwrap();
        let u = url::Url::parse(&with_cid.authorize_url).unwrap();
        assert_eq!(format!("{}{}", u.origin().ascii_serialization(), u.path()), "https://accounts.google.com/o/oauth2/v2/auth");
        let scope = u.query_pairs().find(|(k, _)| k == "scope").map(|(_, v)| v.into_owned()).unwrap_or_default();
        assert!(scope.contains("generative-language"), "{scope}");
        assert_eq!(u.query_pairs().find(|(k, _)| k == "client_id").map(|(_, v)| v.into_owned()).unwrap_or_default(), "google-client-id.apps.googleusercontent.com");
        let no_cid = build_session("google", None, None, None).unwrap();
        assert_eq!(no_cid.authorize_url, "https://aistudio.google.com/apikey");
        assert_eq!(no_cid.code_verifier.len(), 64);
        assert_eq!(no_cid.state.len(), 24);
    }

    #[test]
    fn callback_parsing_extracts_codes_tokens_and_rejects_csrf() {
        let ok = parse_callback("leftafewthingsout://oauth/callback?code=auth-code-42&state=expected-state", Some("expected-state")).unwrap();
        assert_eq!(ok, Callback { code: Some("auth-code-42".into()), access_token: None });
        let q = parse_callback("leftafewthingsout://oauth/callback?access_token=ya29.token-from-query&state=s1", Some("s1")).unwrap();
        assert_eq!(q.access_token.as_deref(), Some("ya29.token-from-query"));
        let h = parse_callback("leftafewthingsout://oauth/callback?state=s2#access_token=ya29.token-from-hash", Some("s2")).unwrap();
        assert_eq!(h.access_token.as_deref(), Some("ya29.token-from-hash"));
        let mismatch = parse_callback("leftafewthingsout://oauth/callback?code=x&state=attacker", Some("expected-state"));
        assert!(mismatch.unwrap_err().to_lowercase().contains("state mismatch"));
        let missing = parse_callback("leftafewthingsout://oauth/callback?code=x", Some("expected-state"));
        assert!(missing.unwrap_err().to_lowercase().contains("missing state"));
        let duplicate = parse_callback("leftafewthingsout://oauth/callback?code=x&state=expected-state&state=attacker", Some("expected-state"));
        assert!(duplicate.unwrap_err().to_lowercase().contains("duplicate state"));
        assert!(parse_callback("leftafewthingsout://oauth/callback?state=s", Some("s")).is_err());
        assert!(parse_callback("not a url", Some("s")).unwrap_err().contains("Malformed"));
        assert!(parse_callback("leftafewthingsout://oauth/callback?error=access_denied&state=s", Some("s")).unwrap_err().contains("access_denied"));
    }

    #[test]
    fn callback_guard_enforces_state_replay_and_timeout() {
        let guard = PkceCallbackGuard::new("state-secret-1234", Duration::from_secs(30)).unwrap();
        assert!(!guard.is_consumed());

        // Mismatched or missing state is rejected without consuming the pending session.
        assert!(guard.consume("leftafewthingsout://oauth/callback?code=bad&state=wrong-state").is_err());
        assert!(guard.consume("leftafewthingsout://oauth/callback?code=bad").is_err());
        assert!(!guard.is_consumed());

        // Valid state succeeds exactly once.
        let cb = guard.consume("leftafewthingsout://oauth/callback?code=good-code&state=state-secret-1234").unwrap();
        assert_eq!(cb, Callback { code: Some("good-code".into()), access_token: None });
        assert!(guard.is_consumed());

        // Replaying the same callback (or any subsequent callback) is strictly rejected.
        let replay = guard.consume("leftafewthingsout://oauth/callback?code=good-code&state=state-secret-1234");
        assert!(replay.unwrap_err().to_lowercase().contains("replay rejected"));

        // Expired guard fails closed with timeout.
        let expired = PkceCallbackGuard::new("state-timeout", Duration::ZERO).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let err = expired.consume("leftafewthingsout://oauth/callback?code=late&state=state-timeout");
        assert!(err.unwrap_err().to_lowercase().contains("timed out"));
    }

    fn send_http_get(addr: SocketAddr, target: &str) -> std::io::Result<String> {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
        let mut resp = String::new();
        stream.read_to_string(&mut resp)?;
        Ok(resp)
    }

    #[test]
    fn loopback_callback_enforces_state_match_and_one_shot_shutdown() {
        let server = LoopbackCallbackServer::bind("loopback-state-xyz").unwrap();
        let addr = server.local_addr();
        assert!(addr.ip().is_loopback());
        assert_eq!(server.redirect_uri(), format!("http://127.0.0.1:{}/oauth/callback", addr.port()));

        let handle = std::thread::spawn(move || server.wait_once(Duration::from_secs(3)));

        // Unrelated browser requests (e.g. favicon) return 404 without terminating wait.
        let fav = send_http_get(addr, "/favicon.ico").unwrap();
        assert!(fav.starts_with("HTTP/1.1 404"), "{fav}");

        // Forged state and missing state are rejected with 400 and never echoed.
        let bad_state = send_http_get(addr, "/oauth/callback?code=evil&state=forged-state").unwrap();
        assert!(bad_state.starts_with("HTTP/1.1 400"), "{bad_state}");
        assert!(!bad_state.contains("forged-state") && !bad_state.contains("evil"));

        let missing_state = send_http_get(addr, "/oauth/callback?code=evil").unwrap();
        assert!(missing_state.starts_with("HTTP/1.1 400"), "{missing_state}");

        // Valid state succeeds with 200 and shuts down the listener immediately.
        let ok = send_http_get(addr, "/oauth/callback?code=auth-code-99&state=loopback-state-xyz").unwrap();
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(!ok.contains("auth-code-99") && !ok.contains("loopback-state-xyz"));

        let cb = handle.join().unwrap().unwrap();
        assert_eq!(cb, Callback { code: Some("auth-code-99".into()), access_token: None });

        // One-shot shutdown: replay attempt after valid callback cannot connect.
        let replay = send_http_get(addr, "/oauth/callback?code=auth-code-99&state=loopback-state-xyz");
        assert!(replay.is_err(), "loopback listener must shut down immediately after one valid callback");
    }

    #[test]
    fn loopback_callback_times_out_and_closes_listener() {
        let server = LoopbackCallbackServer::bind("timeout-state-abc").unwrap();
        let addr = server.local_addr();
        let handle = std::thread::spawn(move || server.wait_once(Duration::from_millis(120)));

        // Wrong-state request does not satisfy wait_once.
        let bad = send_http_get(addr, "/oauth/callback?code=bad&state=wrong").unwrap();
        assert!(bad.starts_with("HTTP/1.1 400"), "{bad}");

        let res = handle.join().unwrap();
        assert!(res.unwrap_err().to_lowercase().contains("timed out"));

        // Listener must be closed after timeout.
        assert!(send_http_get(addr, "/oauth/callback?code=late&state=timeout-state-abc").is_err());
    }

    #[test]
    fn random_verifiers_are_url_safe_and_unique() {
        let a = random_url_safe(64);
        let b = random_url_safe(64);
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| VERIFIER_CHARS.contains(&c)));
        assert!(constant_time_eq(b"same-token", b"same-token"));
        assert!(!constant_time_eq(b"same-token", b"diff-token"));
        assert!(!constant_time_eq(b"short", b"longer"));
        let _ = AuthMethod::OAuthPkce;
    }
}
