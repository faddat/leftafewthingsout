//! RFC 7636 PKCE (S256) for the 1-tap provider sign-ins — the Rust port of the mobile app's
//! pure-JS SHA-256 + base64url implementation. Verifier and state are 64 / 24 url-safe chars,
//! the challenge is `base64url(sha256(verifier))` without padding.
//!
//! Flow: [`build_session`] → open `authorize_url` in the system browser → the provider
//! redirects to `leftafewthingsout://oauth/callback?code=…&state=…` → the deep-link handler
//! calls [`parse_callback`] and [`exchange_code`]; the returned credential goes straight to
//! the OS keychain.

use data_encoding::BASE64URL_NOPAD;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const REDIRECT_URI: &str = "leftafewthingsout://oauth/callback";
const VERIFIER_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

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

/// Validate a callback URL (`state` must match when the provider sends one).
pub fn parse_callback(callback_url: &str, expected_state: Option<&str>) -> Result<Callback, String> {
    let u = url::Url::parse(callback_url.trim()).map_err(|_| "Malformed OAuth callback URL".to_string())?;
    let q = u.query_pairs().into_owned().collect::<Vec<_>>();
    let get = |k: &str| q.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
    if let Some(err) = get("error") {
        return Err(format!("OAuth provider returned error: {err}"));
    }
    if let (Some(expected), Some(got)) = (expected_state.filter(|s| !s.is_empty()), get("state")) {
        if got != expected {
            return Err("OAuth state mismatch (CSRF protection triggered)".into());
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
        assert!(parse_callback("leftafewthingsout://oauth/callback?state=s", Some("s")).is_err());
        assert!(parse_callback("not a url", Some("s")).unwrap_err().contains("Malformed"));
        assert!(parse_callback("leftafewthingsout://oauth/callback?error=access_denied&state=s", Some("s")).unwrap_err().contains("access_denied"));
    }

    #[test]
    fn random_verifiers_are_url_safe_and_unique() {
        let a = random_url_safe(64);
        let b = random_url_safe(64);
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| VERIFIER_CHARS.contains(&c)));
        let _ = AuthMethod::OAuthPkce;
    }
}
