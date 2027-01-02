//! Endpoint ticket parsing, validation and redaction.
//!
//! Two ticket generations exist in the wild:
//!
//! * `endpoint…` — [`EndpointTicket`] from `iroh-tickets` v1 (iroh 1.x, dumbpipe ≥ v0.40,
//!   what `join.bash` ships as `DEFAULT_PUBLIC_IROH_TICKET`).
//! * `node…` — legacy iroh 0.x `NodeTicket`. The 0.x and 1.x stacks cannot talk to each
//!   other, so we refuse these with an actionable message instead of a TLS handshake error.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::str::FromStr;
use std::time::Duration;

use iroh_base::{EndpointAddr, EndpointId};
use iroh_tickets::endpoint::EndpointTicket;

/// Longest ticket we accept before even looking at it (base32 of id + a few addrs).
pub const MAX_TICKET_LEN: usize = 1024;
pub const MIN_TICKET_LEN: usize = 36;
/// Prefix of the current ticket generation.
pub const ENDPOINT_PREFIX: &str = "endpoint";
/// Prefix of the legacy iroh 0.x ticket generation.
pub const LEGACY_NODE_PREFIX: &str = "node";
/// How long to wait for a relay/home-address to settle before minting a ticket (dumbpipe's
/// `ONLINE_TIMEOUT`).
pub const ONLINE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum TicketError {
    #[error("ticket is empty")]
    Empty,
    #[error("ticket looks like a legacy iroh 0.x 'node…' ticket; this build speaks iroh 1.x — ask the hub for an 'endpoint…' ticket (dumbpipe ≥ v0.40 `listen-tcp`)")]
    LegacyNodeTicket,
    #[error("ticket has an invalid prefix or charset (expected lowercase base32 'a-z2-7' after 'endpoint')")]
    Malformed,
    #[error("ticket length {0} is outside {MIN_TICKET_LEN}..{MAX_TICKET_LEN}")]
    TooLong(usize),
    #[error("ticket decoded but is not a valid endpoint ticket: {0}")]
    Parse(#[from] iroh_tickets::ParseError),
}

/// Result of a cheap, non-failing classification of a string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTicket {
    /// Current-generation ticket that parsed into an [`EndpointTicket`].
    Endpoint(EndpointTicket),
    /// Legacy `node…` ticket (iroh 0.x) — cannot be used with iroh 1.x.
    LegacyNode,
    /// Not a ticket at all (URLs, deep links, random text).
    NotATicket,
}

/// True when the string has the *shape* of a ticket (used by UIs before a full parse).
pub fn looks_like_ticket(s: &str) -> bool {
    let t = s.trim();
    if t.len() < MIN_TICKET_LEN || t.len() > MAX_TICKET_LEN {
        return false;
    }
    let body = match t.strip_prefix(ENDPOINT_PREFIX) {
        Some(b) => b,
        None => match t.strip_prefix(LEGACY_NODE_PREFIX) {
            Some(b) => b,
            None => return false,
        },
    };
    !body.is_empty() && body.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

/// Classify a string without failing: tickets decode, legacy tickets are flagged, anything
/// else is [`ParsedTicket::NotATicket`].
pub fn classify(s: &str) -> ParsedTicket {
    let t = s.trim();
    if !looks_like_ticket(t) {
        return ParsedTicket::NotATicket;
    }
    if t.starts_with(LEGACY_NODE_PREFIX) {
        return ParsedTicket::LegacyNode;
    }
    match EndpointTicket::from_str(t) {
        Ok(ticket) => ParsedTicket::Endpoint(ticket),
        Err(_) => ParsedTicket::NotATicket,
    }
}

/// Strictly validate and decode an `endpoint…` ticket (mirrors `join.bash`'s regex gate:
/// `^(endpoint|node)[a-z2-7]+$`, 36..=1024 chars, whitespace stripped).
pub fn parse_ticket(input: &str) -> std::result::Result<EndpointTicket, TicketError> {
    let t = input.trim();
    if t.is_empty() {
        return Err(TicketError::Empty);
    }
    if t.len() > MAX_TICKET_LEN {
        return Err(TicketError::TooLong(t.len()));
    }
    if t.len() < MIN_TICKET_LEN {
        return Err(TicketError::Malformed);
    }
    if t.starts_with(LEGACY_NODE_PREFIX) {
        return Err(TicketError::LegacyNodeTicket);
    }
    let body = t.strip_prefix(ENDPOINT_PREFIX).ok_or(TicketError::Malformed)?;
    if body.is_empty() || !body.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7')) {
        return Err(TicketError::Malformed);
    }
    EndpointTicket::from_str(t).map_err(TicketError::Parse)
}

/// `endpointadevan3tl2ahd…6yfenyy2baa` → `endpointadevan3…nyy2baa` (first 14 + `…` + last 6,
/// the shape `join.bash` prints so logs on both sides can be correlated).
pub fn redact(ticket: &str) -> String {
    let t = ticket.trim();
    let char_count = t.chars().count();
    if char_count <= 24 {
        return "endpoint…".to_string();
    }
    let prefix: String = t.chars().take(14).collect();
    let suffix: String = t.chars().skip(char_count - 6).collect();
    format!("{prefix}…{suffix}")
}

/// Extract the relay URLs a ticket advertises (useful for diagnostics / UI).
pub fn relay_urls(ticket: &EndpointTicket) -> Vec<String> {
    ticket.endpoint_addr().relay_urls().map(|u| u.to_string()).collect()
}

/// Extract the direct IP addresses a ticket advertises.
pub fn ip_addrs(ticket: &EndpointTicket) -> Vec<std::net::SocketAddr> {
    ticket.endpoint_addr().ip_addrs().copied().collect()
}

/// Build a loopback-only ticket from an endpoint id and one UDP socket address. Used by the
/// integration tests and by the embedded gateway when it hands its address to the app.
pub fn loopback_ticket(id: EndpointId, addr: std::net::SocketAddr) -> EndpointTicket {
    EndpointTicket::new(EndpointAddr::from_parts(id, [iroh_base::TransportAddr::Ip(addr)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    /// A complete, hub-style ticket minted for the test from a throwaway key: a relay URL and a
    /// UDP address. Tests must never carry a real hub's ticket — a ticket is a credential.
    fn minted_ticket() -> EndpointTicket {
        let key = iroh::SecretKey::generate();
        let relay = iroh_base::RelayUrl::from_str("https://relay.example/").unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:4000".parse().unwrap();
        EndpointTicket::new(EndpointAddr::from_parts(key.public(), [iroh_base::TransportAddr::Relay(relay), iroh_base::TransportAddr::Ip(addr)]))
    }

    #[test]
    fn accepts_a_complete_hub_style_ticket() {
        let text = minted_ticket().to_string();
        assert!(text.starts_with(ENDPOINT_PREFIX), "iroh 1.x tickets start with this prefix: {text}");
        let t = parse_ticket(&text).expect("a complete ticket must parse");
        let relays = relay_urls(&t);
        assert_eq!(relays.len(), 1, "the ticket should carry its relay url");
        assert!(relays[0].starts_with("https://relay.example"), "{}", relays[0]);
        assert_eq!(t.to_string(), text, "parse and print round-trip");
    }

    #[test]
    fn strips_whitespace_and_redacts() {
        let sample = minted_ticket().to_string();
        let t = parse_ticket(&format!("  {sample}\n")).unwrap();
        assert_eq!(redact(&t.to_string()), format!("{}…{}", &sample[..14], &sample[sample.len() - 6..]));
    }

    #[test]
    fn rejects_legacy_node_tickets_with_actionable_error() {
        let err = parse_ticket("nodeabcdefghijklmnopqrstuvwxyz234567").unwrap_err();
        assert!(matches!(err, TicketError::LegacyNodeTicket));
        assert!(err.to_string().contains("iroh 1.x"));
        assert_eq!(classify("nodeabcdefghijklmnopqrstuvwxyz234567"), ParsedTicket::LegacyNode);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(matches!(parse_ticket(""), Err(TicketError::Empty)));
        assert!(matches!(parse_ticket("   "), Err(TicketError::Empty)));
        assert!(matches!(parse_ticket("node"), Err(TicketError::Malformed)));
        assert!(matches!(parse_ticket("endpoint"), Err(TicketError::Malformed)));
        assert!(matches!(parse_ticket("endpoint!!!!not-base32!!!!"), Err(TicketError::Malformed)));
        assert!(matches!(parse_ticket("endpoint0abcdef"), Err(TicketError::Malformed))); // 0/1 are not in a-z2-7
        assert!(matches!(parse_ticket(&format!("endpoint{}", "a".repeat(2000))), Err(TicketError::TooLong(_))));
        assert!(!looks_like_ticket("http://127.0.0.1:7420"));
        assert!(looks_like_ticket(&minted_ticket().to_string()));
    }

    #[test]
    fn classify_round_trips_a_minted_ticket() {
        let key = iroh::SecretKey::generate();
        let addr: std::net::SocketAddr = "127.0.0.1:4000".parse().unwrap();
        let ticket = loopback_ticket(key.public(), addr);
        match classify(&ticket.to_string()) {
            ParsedTicket::Endpoint(t) => assert_eq!(ip_addrs(&t), vec![addr]),
            other => panic!("expected Endpoint, got {other:?}"),
        }
    }

    #[test]
    fn redact_handles_short_boundary_whitespace_and_utf8() {
        // Empty and short values (<= 24 chars) collapse to the placeholder without leaking input.
        assert_eq!(redact(""), "endpoint…");
        assert_eq!(redact("   \t\n "), "endpoint…");
        assert_eq!(redact("short-secret"), "endpoint…");
        let len24 = "a".repeat(24);
        assert_eq!(redact(&len24), "endpoint…");

        // Boundary at 25 chars keeps first 14 + ellipsis + last 6.
        let len25 = "endpoint123456MIDDLE78901";
        assert_eq!(len25.chars().count(), 25);
        assert_eq!(redact(len25), "endpoint123456…E78901");
        assert_eq!(redact(&format!("  \n{len25}\t ")), "endpoint123456…E78901");

        // Multi-byte UTF-8 input never panics on char boundaries.
        let utf8_short = "é".repeat(20); // 40 bytes, 20 chars -> placeholder
        assert_eq!(redact(&utf8_short), "endpoint…");
        let utf8_long = format!("endpoint{}suffix", "🔑".repeat(12));
        let redacted_utf8 = redact(&utf8_long);
        assert!(redacted_utf8.starts_with("endpoint🔑🔑🔑🔑🔑🔑…"));
        assert!(redacted_utf8.ends_with("suffix"));

        // Minted ticket redaction hides the interior bytes so raw tickets are never echoed.
        let raw = minted_ticket().to_string();
        let redacted = redact(&raw);
        assert_ne!(redacted, raw);
        assert!(!redacted.contains(&raw[14..raw.len() - 6]));
    }
}
