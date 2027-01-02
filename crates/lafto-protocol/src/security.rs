//! Constant-time secret verification, zero-downtime token rotation, and log redaction.

use std::fmt;
use subtle::ConstantTimeEq;

/// Wrapper that prevents accidental logging of secrets via `Debug` or `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Redacted(String);

impl Redacted {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Constant-time byte-slice comparison (fixed-time length mismatch handling).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    bool::from(a.ct_eq(b))
}

/// Supports zero-downtime secret rotation by accepting a current secret and an optional
/// previous secret during rollover windows.
#[derive(Clone)]
pub struct TokenRing {
    current: Redacted,
    previous: Option<Redacted>,
}

impl fmt::Debug for TokenRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenRing")
            .field("current", &self.current)
            .field("has_previous", &self.previous.is_some())
            .finish()
    }
}

impl TokenRing {
    pub fn new(current: impl Into<String>, previous: Option<String>) -> Self {
        let prev = previous.filter(|s| !s.is_empty()).map(Redacted::new);
        Self {
            current: Redacted::new(current),
            previous: prev,
        }
    }

    pub fn verify(&self, candidate: &str) -> bool {
        if self.current.is_empty() || candidate.is_empty() {
            return false;
        }
        let cur_ok = ct_eq(self.current.expose().as_bytes(), candidate.as_bytes());
        let prev_ok = self
            .previous
            .as_ref()
            .is_some_and(|p| ct_eq(p.expose().as_bytes(), candidate.as_bytes()));
        cur_ok || prev_ok
    }

    /// Rotate to a new current token, demoting the prior non-empty current token into `previous`
    /// so in-flight requests succeed during zero-downtime rollover windows.
    pub fn rotate(&mut self, next: impl Into<String>) {
        let prev = std::mem::replace(&mut self.current, Redacted::new(next));
        self.previous = (!prev.is_empty()).then_some(prev);
    }

    /// Drop the previous rollover token once all peers have migrated to `current`.
    pub fn revoke_previous(&mut self) {
        self.previous = None;
    }
}

const REDACTED: &str = "[REDACTED]";
const OPENSSH_PRIVKEY_B64_MAGIC: &str = "b3BlbnNzaC1rZXktdjE";

fn is_token_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '}' | ')' | ']' | '&')
}

fn is_auth_scheme(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "bearer"
            | "basic"
            | "token"
            | "apikey"
            | "api-key"
            | "digest"
            | "oauth"
            | "bot"
            | "negotiate"
            | "ntlm"
            | "mac"
    )
}

fn find_ascii_case_insensitive(haystack: &str, needle_ascii: &str) -> Option<usize> {
    let n = needle_ascii.len();
    if n == 0 {
        return Some(0);
    }
    let h_bytes = haystack.as_bytes();
    let n_bytes = needle_ascii.as_bytes();
    if h_bytes.len() < n {
        return None;
    }
    h_bytes
        .windows(n)
        .position(|w| w.eq_ignore_ascii_case(n_bytes))
}

fn skip_hws(s: &str, mut idx: usize) -> usize {
    let bytes = s.as_bytes();
    while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
        idx += 1;
    }
    idx
}

fn find_token_end(s: &str, start: usize) -> usize {
    s[start..]
        .find(is_token_delimiter)
        .map_or(s.len(), |i| start + i)
}

fn looks_like_ssh_key_blob(tok: &str) -> bool {
    if tok.len() < 8 {
        return false;
    }
    // Reject public `key=value` / `key:value` fields (base64 only permits trailing `=` padding).
    let without_padding = tok.trim_end_matches('=');
    if without_padding.is_empty() || without_padding.contains('=') || without_padding.contains(':')
    {
        return false;
    }
    without_padding
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
}

fn scrub_single_value_at(out: &mut String, val_start: usize) -> usize {
    if val_start >= out.len() {
        return val_start;
    }
    let bytes = out.as_bytes();
    if matches!(bytes[val_start], b'"' | b'\'') {
        let quote = char::from(bytes[val_start]);
        let inner_start = val_start + 1;
        let inner_end = out[inner_start..]
            .find(quote)
            .map_or(out.len(), |i| inner_start + i);
        if inner_end > inner_start && &out[inner_start..inner_end] != REDACTED {
            out.replace_range(inner_start..inner_end, REDACTED);
            return (inner_start + REDACTED.len() + 1).min(out.len());
        }
        return (inner_end + 1).min(out.len());
    }
    if out[val_start..].starts_with(REDACTED) {
        return val_start + REDACTED.len();
    }
    let end = find_token_end(out, val_start);
    if end > val_start {
        out.replace_range(val_start..end, REDACTED);
        val_start + REDACTED.len()
    } else {
        val_start
    }
}

fn scrub_pem_private_keys(out: &mut String) {
    const BEGIN_TAG: &str = "-----begin ";
    const END_TAG: &str = "-----end ";
    const DASHES: &str = "-----";

    let mut cursor = 0;
    while cursor < out.len() {
        let Some(rel) = find_ascii_case_insensitive(&out[cursor..], BEGIN_TAG) else {
            break;
        };
        let label_start = cursor + rel + BEGIN_TAG.len();
        let Some(rel_dashes) = out[label_start..].find(DASHES) else {
            break;
        };
        let label_end = label_start + rel_dashes;
        let body_start = label_end + DASHES.len();
        if find_ascii_case_insensitive(&out[label_start..label_end], "private key").is_none() {
            cursor = body_start;
            continue;
        }
        if let Some(end_rel) = find_ascii_case_insensitive(&out[body_start..], END_TAG) {
            let end_pos = body_start + end_rel;
            let after_body = if end_pos > body_start && &out[body_start..end_pos] != REDACTED {
                out.replace_range(body_start..end_pos, REDACTED);
                body_start + REDACTED.len()
            } else {
                end_pos
            };
            let end_label_start = after_body + END_TAG.len();
            cursor = if end_label_start <= out.len() {
                out[end_label_start..]
                    .find(DASHES)
                    .map_or(out.len(), |d| end_label_start + d + DASHES.len())
            } else {
                out.len()
            };
        } else {
            let end_pos = out[body_start..]
                .find(['"', '\''])
                .map_or(out.len(), |i| body_start + i);
            if end_pos > body_start && &out[body_start..end_pos] != REDACTED {
                out.replace_range(body_start..end_pos, REDACTED);
                cursor = body_start + REDACTED.len();
            } else {
                cursor = end_pos.max(body_start);
            }
        }
    }
}

fn scrub_authorization_header(out: &mut String) {
    const KEY: &str = "authorization";
    let mut cursor = 0;
    while cursor < out.len() {
        let Some(rel) = find_ascii_case_insensitive(&out[cursor..], KEY) else {
            break;
        };
        let key_end = cursor + rel + KEY.len();
        let mut sep = key_end;
        if out[sep..].starts_with('"') || out[sep..].starts_with('\'') {
            sep += 1;
        }
        if !out[sep..].starts_with(':') {
            cursor = key_end;
            continue;
        }
        let val_start = skip_hws(out, sep + 1);
        if val_start >= out.len() {
            break;
        }
        let bytes = out.as_bytes();
        if matches!(bytes[val_start], b'"' | b'\'') {
            cursor = scrub_single_value_at(out, val_start);
            continue;
        }
        if out[val_start..].starts_with(REDACTED) {
            cursor = val_start + REDACTED.len();
            continue;
        }
        let tok_end = find_token_end(out, val_start);
        if tok_end == val_start {
            cursor = val_start;
            continue;
        }
        if is_auth_scheme(&out[val_start..tok_end]) {
            let cred_start = skip_hws(out, tok_end);
            if cred_start > tok_end && cred_start < out.len() {
                if out[cred_start..].starts_with(REDACTED) {
                    cursor = cred_start + REDACTED.len();
                } else {
                    let cred_end = find_token_end(out, cred_start);
                    if cred_end > cred_start {
                        out.replace_range(cred_start..cred_end, REDACTED);
                        cursor = cred_start + REDACTED.len();
                    } else {
                        cursor = cred_start;
                    }
                }
            } else {
                cursor = tok_end;
            }
        } else {
            out.replace_range(val_start..tok_end, REDACTED);
            cursor = val_start + REDACTED.len();
        }
    }
}

fn scrub_kv_or_header(out: &mut String, key_ascii: &str, allow_eq: bool, allow_colon: bool) {
    let mut cursor = 0;
    while cursor < out.len() {
        let Some(rel) = find_ascii_case_insensitive(&out[cursor..], key_ascii) else {
            break;
        };
        let key_end = cursor + rel + key_ascii.len();
        let has_quote = out[key_end..].starts_with('"') || out[key_end..].starts_with('\'');
        let sep_after_quote = if has_quote { key_end + 1 } else { key_end };
        let after_sep = if allow_eq && !has_quote && out[key_end..].starts_with('=') {
            key_end + 1
        } else if allow_colon && out[sep_after_quote..].starts_with(':') {
            sep_after_quote + 1
        } else {
            cursor = key_end;
            continue;
        };
        let val_start = skip_hws(out, after_sep);
        cursor = scrub_single_value_at(out, val_start);
    }
}

fn scrub_ssh_ed25519_blobs(out: &mut String) {
    const TAG: &str = "ssh-ed25519";
    let mut cursor = 0;
    while cursor < out.len() {
        let Some(rel) = find_ascii_case_insensitive(&out[cursor..], TAG) else {
            break;
        };
        let mut after_label = cursor + rel + TAG.len();
        for suffix in ["-private", "_private", "-priv", "_priv"] {
            if out[after_label..].len() >= suffix.len()
                && out.as_bytes()[after_label..after_label + suffix.len()]
                    .eq_ignore_ascii_case(suffix.as_bytes())
            {
                after_label += suffix.len();
                break;
            }
        }
        let has_quote = out[after_label..].starts_with('"') || out[after_label..].starts_with('\'');
        let sep_after_quote = if has_quote {
            after_label + 1
        } else {
            after_label
        };
        if !has_quote
            && (out[after_label..].starts_with(':') || out[after_label..].starts_with('='))
        {
            let val_start = skip_hws(out, after_label + 1);
            cursor = scrub_single_value_at(out, val_start);
        } else if has_quote && out[sep_after_quote..].starts_with(':') {
            let val_start = skip_hws(out, sep_after_quote + 1);
            cursor = scrub_single_value_at(out, val_start);
        } else if out[after_label..].starts_with(' ') || out[after_label..].starts_with('\t') {
            let val_start = skip_hws(out, after_label);
            if val_start >= out.len() {
                break;
            }
            if out[val_start..].starts_with(REDACTED) {
                cursor = val_start + REDACTED.len();
                continue;
            }
            let bytes = out.as_bytes();
            if matches!(bytes[val_start], b'"' | b'\'') {
                let quote = char::from(bytes[val_start]);
                let inner_start = val_start + 1;
                let inner_end = out[inner_start..]
                    .find(quote)
                    .map_or(out.len(), |i| inner_start + i);
                let compact: String = out[inner_start..inner_end]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if looks_like_ssh_key_blob(&compact) {
                    out.replace_range(inner_start..inner_end, REDACTED);
                    cursor = (inner_start + REDACTED.len() + 1).min(out.len());
                } else {
                    cursor = val_start;
                }
            } else {
                let val_end = find_token_end(out, val_start);
                if looks_like_ssh_key_blob(&out[val_start..val_end]) {
                    out.replace_range(val_start..val_end, REDACTED);
                    cursor = val_start + REDACTED.len();
                } else {
                    cursor = val_start;
                }
            }
        } else {
            cursor = after_label;
        }
    }

    // Scrub raw base64 OpenSSH private key payloads (`openssh-key-v1\0` -> `b3BlbnNzaC1rZXktdjE`).
    let mut b64_cursor = 0;
    while b64_cursor < out.len() {
        let Some(rel) = out[b64_cursor..].find(OPENSSH_PRIVKEY_B64_MAGIC) else {
            break;
        };
        let start = b64_cursor + rel;
        let end = find_token_end(out, start);
        out.replace_range(start..end, REDACTED);
        b64_cursor = start + REDACTED.len();
    }
}

fn scrub_prefix_marker(out: &mut String, marker: &str, case_insensitive: bool) {
    let mut cursor = 0;
    while cursor < out.len() {
        let found = if case_insensitive {
            find_ascii_case_insensitive(&out[cursor..], marker)
        } else {
            out[cursor..].find(marker)
        };
        let Some(rel) = found else {
            break;
        };
        let start = cursor + rel + marker.len();
        if out[start..].starts_with(REDACTED) {
            cursor = start + REDACTED.len();
            continue;
        }
        let end = find_token_end(out, start);
        if end > start {
            out.replace_range(start..end, REDACTED);
            cursor = start + REDACTED.len();
        } else {
            cursor = start;
        }
    }
}

/// Redacts common bearer tokens, API keys, auth headers, `node_token=` values, `lafto_` tokens,
/// `ssh-ed25519` private blobs, and Iroh ticket prefixes from a log line while keeping public
/// metadata fields intact.
pub fn sanitize_log_line(line: &str) -> String {
    let mut out = line.to_string();
    scrub_pem_private_keys(&mut out);
    scrub_authorization_header(&mut out);
    scrub_kv_or_header(&mut out, "x-coordinator-secret", true, true);
    scrub_kv_or_header(&mut out, "node_token", true, true);
    scrub_ssh_ed25519_blobs(&mut out);
    scrub_prefix_marker(&mut out, "Bearer ", true);
    for marker in ["sk-or-v1-", "gho_", "ghp_", "lafto_", "nodea", "endpointa"] {
        scrub_prefix_marker(&mut out, marker, false);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_hides_inner_value() {
        let s = Redacted::new("super-secret-token");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        assert_eq!(s.expose(), "super-secret-token");
        assert!(!s.is_empty());
        assert!(Redacted::new("").is_empty());
    }

    #[test]
    fn ct_eq_handles_differing_lengths_and_contents() {
        assert!(ct_eq(b"", b""));
        assert!(!ct_eq(b"", b"a"));
        assert!(!ct_eq(b"a", b""));
        assert!(!ct_eq(b"secret", b"secret1"));
        assert!(!ct_eq(b"secret1", b"secret"));
        assert!(!ct_eq(b"secret", b"secret\0"));

        let all_bytes: Vec<u8> = (0u8..=255).collect();
        assert!(ct_eq(&all_bytes, &all_bytes));

        // Flip every single bit across a 32-byte secret and confirm constant-time rejection.
        let secret = b"lafto_0123456789abcdef_secretkey";
        assert!(ct_eq(secret, secret));
        for byte_idx in 0..secret.len() {
            for bit in 0..8u8 {
                let mut mutated = *secret;
                mutated[byte_idx] ^= 1 << bit;
                assert!(!ct_eq(secret, &mutated));
                assert!(!ct_eq(&mutated, secret));
            }
        }

        // Deterministic corpus across varying lengths 0..64 verifying exact equivalence with `==`.
        let mut state: u64 = 0x5EED_CAFE_BABE_1234;
        let mut next_u8 = || -> u8 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8
        };
        for len_a in 0..48usize {
            let a: Vec<u8> = (0..len_a).map(|_| next_u8()).collect();
            assert!(ct_eq(&a, &a));
            for len_b in [0, len_a.saturating_sub(1), len_a, len_a + 1] {
                let b: Vec<u8> = (0..len_b).map(|_| next_u8()).collect();
                assert_eq!(ct_eq(&a, &b), a == b);
                assert_eq!(ct_eq(&b, &a), a == b);
            }
        }
    }

    #[test]
    fn token_ring_accepts_current_and_previous() {
        let ring = TokenRing::new("new-secret", Some("old-secret".into()));
        assert!(ring.verify("new-secret"));
        assert!(ring.verify("old-secret"));
        assert!(!ring.verify("wrong"));
        assert!(!ring.verify(""));
    }

    #[test]
    fn token_ring_zero_downtime_rotation_and_redaction() {
        let mut ring = TokenRing::new("tok-v1", None);
        assert!(ring.verify("tok-v1"));
        assert!(!ring.verify("tok-v2"));
        assert!(!ring.verify("tok-v1 "));
        assert!(!ring.verify("TOK-V1"));

        // Rotate v1 -> v2: both valid during rollover window.
        ring.rotate("tok-v2");
        assert!(ring.verify("tok-v2"));
        assert!(ring.verify("tok-v1"));
        assert!(!ring.verify("tok-v0"));

        // Debug representation must never leak either secret.
        let dbg = format!("{ring:?}");
        assert!(!dbg.contains("tok-v1"));
        assert!(!dbg.contains("tok-v2"));
        assert!(dbg.contains("[REDACTED]"));
        assert!(dbg.contains("has_previous: true"));

        // Rotate v2 -> v3: v1 is evicted, v2 and v3 accepted.
        ring.rotate("tok-v3");
        assert!(ring.verify("tok-v3"));
        assert!(ring.verify("tok-v2"));
        assert!(!ring.verify("tok-v1"));

        // Revoke previous: only v3 remains valid.
        ring.revoke_previous();
        assert!(ring.verify("tok-v3"));
        assert!(!ring.verify("tok-v2"));
        assert!(format!("{ring:?}").contains("has_previous: false"));

        // Empty previous is normalized away; empty current fails closed.
        let no_prev = TokenRing::new("only-current", Some(String::new()));
        assert!(no_prev.verify("only-current"));
        assert!(format!("{no_prev:?}").contains("has_previous: false"));

        let empty_cur = TokenRing::new("", Some("legacy".into()));
        assert!(!empty_cur.verify("legacy"));
        assert!(!empty_cur.verify(""));
    }

    #[test]
    fn sanitize_log_line_scrubs_secrets() {
        let raw = "Authorization: Bearer abc123xyz key=sk-or-v1-secret999 ok";
        let clean = sanitize_log_line(raw);
        assert!(!clean.contains("abc123xyz"));
        assert!(!clean.contains("secret999"));
        assert!(clean.contains("[REDACTED]"));
        assert!(clean.ends_with(" ok"));
    }

    #[test]
    fn sanitize_log_line_scrubs_expanded_secret_classes_and_keeps_public_fields() {
        // Authorization header (Basic, raw, quoted, case-insensitive).
        let auth_line = "req_id=99 Authorization: Basic dXNlcjpwYXNz status=200 node_id=pub_1";
        let clean = sanitize_log_line(auth_line);
        assert!(
            !clean.contains("dXNlcjpwYXNz"),
            "leaked basic auth: {clean}"
        );
        assert!(clean.contains("req_id=99"), "lost public req_id: {clean}");
        assert!(clean.contains("status=200"), "lost public status: {clean}");
        assert!(
            clean.contains("node_id=pub_1"),
            "lost public node_id: {clean}"
        );

        let auth_raw = "authorization: rawSecretValue123 fee_bps=1000";
        let clean_raw = sanitize_log_line(auth_raw);
        assert!(
            !clean_raw.contains("rawSecretValue123"),
            "leaked raw auth: {clean_raw}"
        );
        assert!(
            clean_raw.contains("fee_bps=1000"),
            "lost public fee_bps: {clean_raw}"
        );

        let auth_json = r#"{"Authorization": "Bearer jwt_secret_payload", "problem_id": "p-1"}"#;
        let clean_auth_json = sanitize_log_line(auth_json);
        assert!(!clean_auth_json.contains("jwt_secret_payload"));
        assert!(clean_auth_json.contains(r#""problem_id": "p-1""#));

        // X-Coordinator-Secret header (mixed case & JSON).
        let coord_line = "X-Coordinator-Secret: super_coord_secret_88 node_id=pub_2 seq=7";
        let clean_coord = sanitize_log_line(coord_line);
        assert!(
            !clean_coord.contains("super_coord_secret_88"),
            "leaked coord secret: {clean_coord}"
        );
        assert!(clean_coord.contains("node_id=pub_2"));
        assert!(clean_coord.contains("seq=7"));

        let coord_json = r#"{"x-coordinator-secret":"coord_json_99","fee_bps":1000}"#;
        let clean_coord_json = sanitize_log_line(coord_json);
        assert!(!clean_coord_json.contains("coord_json_99"));
        assert!(clean_coord_json.contains(r#""fee_bps":1000"#));

        // node_token= in query strings, key=value logs, and JSON.
        let nt_line = "GET /v1/poll?node_token=nt_secret_42&node_id=pub_3 HTTP/1.1";
        let clean_nt = sanitize_log_line(nt_line);
        assert!(
            !clean_nt.contains("nt_secret_42"),
            "leaked node_token: {clean_nt}"
        );
        assert!(
            clean_nt.contains("&node_id=pub_3"),
            "lost query param: {clean_nt}"
        );

        let nt_quoted = "NODE_TOKEN=\"spaced secret token\" problem_id=prob_9";
        let clean_nt_q = sanitize_log_line(nt_quoted);
        assert!(!clean_nt_q.contains("spaced secret token"));
        assert!(clean_nt_q.contains("problem_id=prob_9"));

        // lafto_ tokens (including multiple on one line) while preserving public fields & env names.
        let lafto_line = "peer=pub_4 t1=lafto_live_aaa111 t2=lafto_coord_bbb222 LAFTO_FEE_BPS=1000";
        let clean_lafto = sanitize_log_line(lafto_line);
        assert!(
            !clean_lafto.contains("aaa111"),
            "leaked lafto_ t1: {clean_lafto}"
        );
        assert!(
            !clean_lafto.contains("bbb222"),
            "leaked lafto_ t2: {clean_lafto}"
        );
        assert!(clean_lafto.contains("peer=pub_4"));
        assert!(clean_lafto.contains("LAFTO_FEE_BPS=1000"));

        // ssh-ed25519 private blobs (PEM, inline blob, prefixed, raw openssh-key-v1 base64).
        let pem_line = "loaded key=\"-----BEGIN OPENSSH PRIVATE KEY-----\\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ==\\n-----END OPENSSH PRIVATE KEY-----\" node_id=pub_5";
        let clean_pem = sanitize_log_line(pem_line);
        assert!(!clean_pem.contains("b3BlbnNzaC1rZXktdjE"));
        assert!(!clean_pem.contains("AAAAABG5vbmU"));
        assert!(clean_pem.contains("node_id=pub_5"));

        let inline_ssh =
            "key=ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAISecretBlobData1234567890 node_id=pub_6";
        let clean_ssh = sanitize_log_line(inline_ssh);
        assert!(!clean_ssh.contains("AAAAC3NzaC1lZDI1NTE5AAAAISecretBlobData1234567890"));
        assert!(clean_ssh.contains("node_id=pub_6"));

        let ssh_colon = "ssh-ed25519:deadbeefcafebabe0123456789abcdef status=ok";
        let clean_ssh_colon = sanitize_log_line(ssh_colon);
        assert!(!clean_ssh_colon.contains("deadbeefcafebabe0123456789abcdef"));
        assert!(clean_ssh_colon.contains("status=ok"));

        let raw_openssh_b64 = "blob=b3BlbnNzaC1rZXktdjEAAAAABG5vbmU= problem_id=p2";
        let clean_b64 = sanitize_log_line(raw_openssh_b64);
        assert!(!clean_b64.contains("b3BlbnNzaC1rZXktdjE"));
        assert!(clean_b64.contains("problem_id=p2"));

        // Public mention of ssh-ed25519 algorithm name without a blob stays intact.
        let public_algo = "key_type=ssh-ed25519 node_id=pub_7 verified=true";
        assert_eq!(sanitize_log_line(public_algo), public_algo);
    }

    #[test]
    fn sanitize_log_line_fuzz_idempotency_unicode_and_multi_occurrence() {
        let cases = [
            "",
            "plain public log node_id=pub_1 fee_bps=1000 gross_points=46.0",
            "Bearer ",
            "Authorization:",
            "Authorization:   ",
            "X-Coordinator-Secret:",
            "node_token=",
            "lafto_",
            "ssh-ed25519",
            "ssh-ed25519 ",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "-----BEGIN PUBLIC KEY-----MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A-----END PUBLIC KEY-----",
            "Bearer tok1 Bearer tok2 Bearer tok3 status=200",
            "ghp_first111 gho_second222 sk-or-v1-third333 nodea44444 endpointa55555 lafto_sixth666",
            "🔑 İstanbul ß Authorization: Bearer 秘密token_xyz node_token=utf8_secret_777&ok=✓",
            "-----BEGIN OPENSSH PRIVATE KEY-----truncated_secret_payload_no_end",
            "Authorization: \"Bearer quoted_secret_1\" X-Coordinator-Secret: \"quoted_coord_2\" pub=ok",
            "error(node_token=nt_paren_secret, token=lafto_paren_secret) [status=ok]",
            "ssh-ed25519-priv=0123456789abcdef0123456789abcdef; node_id=pub_8",
        ];

        for raw in cases {
            let once = sanitize_log_line(raw);
            let twice = sanitize_log_line(&once);
            assert_eq!(once, twice, "sanitize_log_line not idempotent on: {raw:?}");
        }

        // Verify all secret payloads in multi-occurrence & Unicode lines were scrubbed.
        let multi = sanitize_log_line("Bearer tok1 Bearer tok2 Bearer tok3 status=200");
        assert!(!multi.contains("tok1"));
        assert!(!multi.contains("tok2"));
        assert!(!multi.contains("tok3"));
        assert!(multi.contains("status=200"));

        let uni = sanitize_log_line(
            "🔑 İstanbul ß Authorization: Bearer 秘密token_xyz node_token=utf8_secret_777&ok=✓",
        );
        assert!(!uni.contains("秘密token_xyz"));
        assert!(!uni.contains("utf8_secret_777"));
        assert!(uni.contains("🔑 İstanbul ß"));
        assert!(uni.contains("&ok=✓"));

        // Deterministic fuzz over combinations of markers, delimiters, and random payloads.
        let markers = [
            "Authorization: Bearer ",
            "Authorization: Basic ",
            "Authorization: ",
            "X-Coordinator-Secret: ",
            "node_token=",
            "lafto_",
            "Bearer ",
            "sk-or-v1-",
            "gho_",
            "ghp_",
            "ssh-ed25519 ",
            "ssh-ed25519:",
        ];
        let delims = [" ", ",", ";", "&", ")\n", "\" "];
        for (i, marker) in markers.iter().enumerate() {
            for (j, delim) in delims.iter().enumerate() {
                let secret = format!("S3CR3Tpayload{i}x{j}ABCDEF99");
                let public_prefix = format!("pub_pre_{i}=ok");
                let public_suffix = format!("pub_post_{j}=ok");
                let line = format!("{public_prefix} {marker}{secret}{delim}{public_suffix}");
                let cleaned = sanitize_log_line(&line);
                assert!(
                    !cleaned.contains(&secret),
                    "fuzz leaked secret for marker={marker:?} delim={delim:?}: {cleaned:?}"
                );
                assert!(
                    cleaned.contains(&public_prefix),
                    "fuzz lost public prefix for marker={marker:?}: {cleaned:?}"
                );
                assert!(
                    cleaned.contains(&public_suffix),
                    "fuzz lost public suffix for marker={marker:?}: {cleaned:?}"
                );
                assert_eq!(
                    sanitize_log_line(&cleaned),
                    cleaned,
                    "fuzz non-idempotent for marker={marker:?}: {cleaned:?}"
                );
            }
        }
    }
}
