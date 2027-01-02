//! Account creation and OAuth callback orchestration, independent of a GUI runtime.
//!
//! Credentials are passed directly to AccountStore and are never formatted or logged.
//! The host supplies token exchange scheduling so this module does not depend on Tauri.

use std::fmt;

use crate::accounts::{Account, AccountStore};
use crate::llm::AuthMethod;
use crate::pkce::PkceSession;

const REDACTED: &str = "[REDACTED]";

/// Form-neutral input for creating or updating an API-key account.
/// Implements a redacting `Debug` so credentials are never formatted or logged.
pub struct ApiKeyAccountInput<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub model_label: Option<String>,
    pub base_url: Option<String>,
    pub credential: &'a str,
    pub label: &'a str,
    pub existing_id: Option<&'a str>,
}

impl fmt::Debug for ApiKeyAccountInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKeyAccountInput")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("model_label", &self.model_label)
            .field("base_url", &self.base_url)
            .field("credential", &REDACTED)
            .field("label", &self.label)
            .field("existing_id", &self.existing_id)
            .finish()
    }
}

/// Scrub exact sensitive values and common token/secret patterns from an error message
/// so credentials, PKCE verifiers, authorization codes, and bearer tokens never leak.
pub(crate) fn redact_auth_error(message: &str, sensitive: &[&str]) -> String {
    let mut needles: Vec<&str> = Vec::new();
    for &raw in sensitive {
        let trimmed = raw.trim();
        if !raw.is_empty() && !needles.contains(&raw) {
            needles.push(raw);
        }
        if !trimmed.is_empty() && trimmed != raw && !needles.contains(&trimmed) {
            needles.push(trimmed);
        }
    }
    needles.sort_by(|a, b| b.len().cmp(&a.len()));

    let mut out = message.to_string();
    for needle in needles {
        if needle.len() >= 4 {
            out = out.replace(needle, REDACTED);
        } else {
            out = replace_bounded_token(&out, needle, REDACTED);
        }
    }
    out = scrub_key_value_secrets(&out);
    out = scrub_auth_header_tokens(&out);
    scrub_prefixed_keys(&out)
}

fn replace_bounded_token(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let bytes = haystack.as_bytes();
    let mut result = String::with_capacity(haystack.len());
    let mut cursor = 0;
    while let Some(rel) = haystack[cursor..].find(needle) {
        let start = cursor + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            result.push_str(&haystack[cursor..start]);
            result.push_str(replacement);
        } else {
            result.push_str(&haystack[cursor..end]);
        }
        cursor = end;
    }
    result.push_str(&haystack[cursor..]);
    result
}

fn is_value_delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '&' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';' | '<' | '>'
        )
}

fn is_key_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '/' | '=')
}

fn scrub_key_value_secrets(input: &str) -> String {
    const KEYS: &[&str] = &[
        "access_token=",
        "refresh_token=",
        "id_token=",
        "code_verifier=",
        "client_secret=",
        "api_key=",
        "apikey=",
        "token=",
        "code=",
        "secret=",
        "state=",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let prev_ok = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let matched = if prev_ok {
            KEYS.iter().find(|k| {
                input
                    .get(i..i + k.len())
                    .is_some_and(|slice| slice.eq_ignore_ascii_case(k))
            })
        } else {
            None
        };
        if let Some(key) = matched {
            let key_end = i + key.len();
            out.push_str(&input[i..key_end]);
            let rest = &input[key_end..];
            let val_len = rest
                .char_indices()
                .find(|&(_, c)| is_value_delimiter(c))
                .map_or(rest.len(), |(idx, _)| idx);
            if val_len > 0 {
                out.push_str(REDACTED);
                i = key_end + val_len;
            } else {
                i = key_end;
            }
        } else if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_auth_header_tokens(input: &str) -> String {
    const SCHEMES: &[&str] = &["bearer", "basic"];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let matched = if prev_ok {
            SCHEMES.iter().find(|s| {
                input
                    .get(i..i + s.len())
                    .is_some_and(|slice| slice.eq_ignore_ascii_case(s))
            })
        } else {
            None
        };
        if let Some(scheme) = matched {
            let scheme_end = i + scheme.len();
            let after_scheme = &input[scheme_end..];
            let ws_len = after_scheme
                .char_indices()
                .find(|&(_, c)| c != ' ' && c != '\t')
                .map_or(after_scheme.len(), |(idx, _)| idx);
            if ws_len > 0 {
                let tok_start = scheme_end + ws_len;
                let rest = &input[tok_start..];
                let tok_len = rest
                    .char_indices()
                    .find(|&(_, c)| is_value_delimiter(c))
                    .map_or(rest.len(), |(idx, _)| idx);
                if tok_len > 0 {
                    out.push_str(&input[i..tok_start]);
                    out.push_str(REDACTED);
                    i = tok_start + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_prefixed_keys(input: &str) -> String {
    const PREFIXES: &[&str] = &["sk-", "xai-", "hf_", "ghp_", "gho_", "AIza"];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let matched = if prev_ok {
            PREFIXES
                .iter()
                .find(|p| input.get(i..i + p.len()).is_some_and(|s| s == **p))
        } else {
            None
        };
        if let Some(prefix) = matched {
            let rest = &input[i + prefix.len()..];
            let suffix_len = rest
                .char_indices()
                .find(|&(_, c)| !is_key_token_char(c))
                .map_or(rest.len(), |(idx, _)| idx);
            if suffix_len >= 4 {
                out.push_str(REDACTED);
                i = i + prefix.len() + suffix_len;
                continue;
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub fn add_api_key_account(
    accounts: &AccountStore,
    input: ApiKeyAccountInput<'_>,
) -> Result<Account, String> {
    accounts
        .add(
            input.provider,
            input.model,
            input.model_label,
            input.base_url,
            AuthMethod::ApiKey,
            input.credential,
            input.label,
            input.existing_id,
        )
        .map_err(|e| redact_auth_error(&e, &[input.credential]))
}

/// Consume a pending sign-in, validate its callback, exchange its code when present,
/// and store the credential. The exchange adapter owns runtime and timeout policy.
/// The existing one-shot pending-session behavior is retained even on failure.
pub fn complete_oauth(
    accounts: &AccountStore,
    callback_url: String,
    exchange: impl FnOnce(PkceSession, String, Option<String>) -> Result<String, String>,
) -> Result<String, String> {
    let pending = accounts
        .take_pending_oauth()
        .ok_or("No sign-in is waiting for a callback (start one from Accounts)")?;
    let base_sensitive = [
        callback_url.as_str(),
        pending.session.state.as_str(),
        pending.session.code_verifier.as_str(),
        pending.session.authorize_url.as_str(),
    ];
    let callback = crate::pkce::parse_callback(&callback_url, Some(&pending.session.state))
        .map_err(|e| redact_auth_error(&e, &base_sensitive))?;
    let code_ref = callback.code.as_deref().unwrap_or("");
    let token_ref = callback.access_token.as_deref().unwrap_or("");
    let credential = match (callback.code.clone(), callback.access_token.clone()) {
        (Some(code), _) => exchange(pending.session.clone(), code, pending.client_id.clone())
            .map_err(|e| {
                redact_auth_error(
                    &e,
                    &[
                        callback_url.as_str(),
                        pending.session.state.as_str(),
                        pending.session.code_verifier.as_str(),
                        pending.session.authorize_url.as_str(),
                        code_ref,
                        token_ref,
                    ],
                )
            })?,
        (None, Some(token)) => token,
        (None, None) => return Err("callback carried neither code nor token".into()),
    };
    let account = accounts
        .add(
            &pending.session.provider_id,
            &pending.model,
            pending.model_label.clone(),
            pending.base_url.clone(),
            AuthMethod::OAuthPkce,
            &credential,
            &pending.label,
            None,
        )
        .map_err(|e| {
            redact_auth_error(
                &e,
                &[
                    callback_url.as_str(),
                    pending.session.state.as_str(),
                    pending.session.code_verifier.as_str(),
                    pending.session.authorize_url.as_str(),
                    code_ref,
                    token_ref,
                    credential.as_str(),
                ],
            )
        })?;
    Ok(account.label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::PendingOAuth;

    fn test_store() -> (tempfile::TempDir, AccountStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = AccountStore::in_memory(dir.path().join("accounts.json"));
        (dir, store)
    }

    #[test]
    fn api_key_input_debug_redacts_credential() {
        let secret = "sk-or-v1-supersecret-credential-9876543210";
        let input = ApiKeyAccountInput {
            provider: "openrouter",
            model: "openrouter/free",
            model_label: Some("OpenRouter Free".into()),
            base_url: None,
            credential: secret,
            label: "Primary OR",
            existing_id: None,
        };
        let compact = format!("{input:?}");
        let pretty = format!("{input:#?}");
        for rendered in [&compact, &pretty] {
            assert!(rendered.contains("openrouter"));
            assert!(rendered.contains("Primary OR"));
            assert!(rendered.contains(REDACTED));
            assert!(!rendered.contains(secret));
            assert!(!rendered.contains("supersecret"));
            assert!(!rendered.contains("sk-or-v1"));
        }
    }

    #[test]
    fn redact_auth_error_scrubs_exact_secrets_headers_queries_and_prefixed_keys() {
        let raw = "HTTP 401 for Bearer eyJhbGciOiJIUzI1NiJ9.secret \
            at https://auth.example/cb?code=authcode_999&state=csrf_state_888&access_token=ya29.tok123 \
            using key sk-or-v1-livekey9999 and hf_abcdef123456 with verifier pkce_ver_777";
        let scrubbed = redact_auth_error(raw, &["pkce_ver_777", "csrf_state_888"]);
        for leaked in [
            "eyJhbGciOiJIUzI1NiJ9.secret",
            "authcode_999",
            "csrf_state_888",
            "ya29.tok123",
            "sk-or-v1-livekey9999",
            "hf_abcdef123456",
            "pkce_ver_777",
        ] {
            assert!(
                !scrubbed.contains(leaked),
                "secret {leaked:?} leaked into: {scrubbed}"
            );
        }
        assert!(scrubbed.contains("Bearer [REDACTED]"));
        assert!(scrubbed.contains("code=[REDACTED]"));
        assert!(scrubbed.contains("state=[REDACTED]"));
        assert!(scrubbed.contains("access_token=[REDACTED]"));

        // Preserves benign errors without corrupting normal words for short tokens.
        assert_eq!(
            redact_auth_error("OAuth state mismatch (CSRF protection triggered)", &["e"]),
            "OAuth state mismatch (CSRF protection triggered)"
        );
        assert_eq!(
            redact_auth_error("failed with tok", &["tok"]),
            "failed with [REDACTED]"
        );

        // Handles multi-byte UTF-8 without panicking.
        let utf8 = redact_auth_error("échec: Bearer tok_utf8_secret — réessayez", &[]);
        assert!(utf8.contains("Bearer [REDACTED]"));
        assert!(!utf8.contains("tok_utf8_secret"));
    }

    #[test]
    fn complete_oauth_never_leaks_tokens_codes_or_verifiers_in_errors() {
        let (_dir, store) = test_store();
        let verifier = "pkce_verifier_secret_value_0123456789abcdef";
        let state_token = "csrf_state_secret_987654";
        let auth_code = "oauth_code_secret_xyz789";
        let session = crate::pkce::build_session(
            "openrouter",
            None,
            None,
            Some((verifier, state_token)),
        )
        .unwrap();

        // Exchange error echoing every sensitive value is scrubbed.
        store.set_pending_oauth(PendingOAuth {
            session: session.clone(),
            client_id: None,
            model: "openrouter/free".into(),
            model_label: None,
            base_url: None,
            label: "OpenRouter OAuth".into(),
        });
        let callback_url = format!(
            "leftafewthingsout://oauth/callback?code={auth_code}&state={state_token}"
        );
        let err = complete_oauth(&store, callback_url, |s, code, _| {
            Err(format!(
                "exchange failed: code={code} verifier={} state={} Bearer eyJsecret.jwt sk-live-999999",
                s.code_verifier, s.state
            ))
        })
        .unwrap_err();
        for leaked in [auth_code, verifier, state_token, "eyJsecret.jwt", "sk-live-999999"] {
            assert!(!err.contains(leaked), "leaked {leaked:?} in error: {err}");
        }
        assert!(err.contains(REDACTED));

        // Provider callback error carrying a prefixed key is scrubbed too.
        store.set_pending_oauth(PendingOAuth {
            session: session.clone(),
            client_id: None,
            model: "openrouter/free".into(),
            model_label: None,
            base_url: None,
            label: "OpenRouter OAuth".into(),
        });
        let err_cb = format!(
            "leftafewthingsout://oauth/callback?error=bad_key_sk-or-v1-secret5555&state={state_token}"
        );
        let err = complete_oauth(&store, err_cb, |_, _, _| Ok("unused".into())).unwrap_err();
        assert!(!err.contains("sk-or-v1-secret5555"));

        // Account storage validation error redacts the exchanged credential.
        store.set_pending_oauth(PendingOAuth {
            session: session.clone(),
            client_id: None,
            model: "".into(),
            model_label: None,
            base_url: None,
            label: "Bad Model".into(),
        });
        let exchanged_cred = "sk-or-v1-exchanged-cred-4321";
        let cb_ok = format!(
            "leftafewthingsout://oauth/callback?code={auth_code}&state={state_token}"
        );
        let err = complete_oauth(&store, cb_ok, |_, _, _| Ok(exchanged_cred.into())).unwrap_err();
        assert!(!err.contains(exchanged_cred));

        // Missing pending session returns a clear error.
        let missing = complete_oauth(
            &store,
            "leftafewthingsout://oauth/callback?code=c&state=s".into(),
            |_, _, _| Ok("unused".into()),
        )
        .unwrap_err();
        assert!(missing.contains("No sign-in is waiting"));

        // Happy path stores credential and returns account label.
        store.set_pending_oauth(PendingOAuth {
            session,
            client_id: None,
            model: "openrouter/free".into(),
            model_label: None,
            base_url: None,
            label: "OpenRouter PKCE".into(),
        });
        let cb_happy = format!(
            "leftafewthingsout://oauth/callback?code={auth_code}&state={state_token}"
        );
        let label = complete_oauth(&store, cb_happy, |_, code, _| {
            assert_eq!(code, auth_code);
            Ok("sk-or-v1-stored-oauth-cred-8888".into())
        })
        .unwrap();
        assert_eq!(label, "OpenRouter PKCE");
        let saved = store.snapshot();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            store.credential(&saved[0].id).unwrap(),
            "sk-or-v1-stored-oauth-cred-8888"
        );
    }

    #[test]
    fn add_api_key_account_validates_and_never_leaks_credential() {
        let (_dir, store) = test_store();
        let secret = "sk-deepseek-secret-key-555555";

        let empty_err = add_api_key_account(
            &store,
            ApiKeyAccountInput {
                provider: "deepseek",
                model: "deepseek-reasoner",
                model_label: None,
                base_url: None,
                credential: "   ",
                label: "Empty",
                existing_id: None,
            },
        )
        .unwrap_err();
        assert_eq!(empty_err, "credential is required");

        let bad_model_err = add_api_key_account(
            &store,
            ApiKeyAccountInput {
                provider: "deepseek",
                model: "definitely-not-a-model",
                model_label: None,
                base_url: None,
                credential: secret,
                label: "Bad",
                existing_id: None,
            },
        )
        .unwrap_err();
        assert!(!bad_model_err.contains(secret));

        let acc = add_api_key_account(
            &store,
            ApiKeyAccountInput {
                provider: "deepseek",
                model: "deepseek-reasoner",
                model_label: None,
                base_url: None,
                credential: secret,
                label: "DeepSeek Key",
                existing_id: None,
            },
        )
        .unwrap();
        assert_eq!(acc.label, "DeepSeek Key");
        assert_eq!(store.credential(&acc.id).unwrap(), secret);
    }
}
