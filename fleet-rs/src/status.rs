//! Unified `lts-fleet status` client, parser, sanitizer, and terminal table formatter.

use std::{
    collections::BTreeMap,
    env,
    fmt::Write as FmtWrite,
    io::{Read, Write as IoWrite},
    net::{TcpStream, ToSocketAddrs},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use lafto_protocol::security::sanitize_log_line;
use serde_json::{json, Map, Value};

pub const DEFAULT_HUB_URL: &str = "http://127.0.0.1:7420";
pub const STALE_PEER_THRESHOLD_SECS: u64 = 300;
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const PRIMARY_CURSORS: [&str; 3] = ["oeis-a085053", "oeis-a000215", "euler-sextic-f"];

pub const STATUS_USAGE: &str = "lts-fleet status [--hub http://127.0.0.1:7420] [--json]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusArgs {
    pub hub_url: Option<String>,
    pub json: bool,
    pub help: bool,
}

impl StatusArgs {
    pub fn resolved_hub_url(&self) -> String {
        if let Some(url) = &self.hub_url {
            return url.clone();
        }
        if let Ok(env_url) = env::var("LTS_HUB") {
            let trimmed = env_url.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        DEFAULT_HUB_URL.to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub health_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerHealth {
    Active,
    Stale,
    Offline,
}

impl PeerHealth {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "ACTIVE",
            Self::Stale => "STALE (>300s)",
            Self::Offline => "OFFLINE",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerStatus {
    pub name: String,
    pub health: PeerHealth,
    pub age_secs: Option<u64>,
    pub reported_status: String,
    pub cpu_temp_c: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub gpu_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatusReport {
    pub hub_url: String,
    pub ok: bool,
    pub version: String,
    pub transport: String,
    pub hub_host: String,
    pub hub_cpu_temp_c: Option<f64>,
    pub hub_gpu_temp_c: Option<f64>,
    pub hub_cpu_pct: Option<f64>,
    pub hub_gpu_pct: Option<f64>,
    pub queue_depth: Option<u64>,
    pub pending_verifications: Option<u64>,
    pub ledger_length: Option<u64>,
    pub ledger_head_sha256: Option<String>,
    pub leases_issued: Option<u64>,
    pub hits_count: Option<u64>,
    pub stale_peers_pruned: u64,
    pub public_nodes_online: Option<u64>,
    pub public_nodes_registered: Option<u64>,
    pub cursors: Vec<(String, Option<String>)>,
    pub peers: Vec<PeerStatus>,
}

impl StatusReport {
    pub fn active_peer_count(&self) -> usize {
        self.peers.iter().filter(|p| p.health.is_active()).count()
    }

    pub fn stale_or_offline_peer_count(&self) -> usize {
        self.peers.iter().filter(|p| !p.health.is_active()).count()
            + self.stale_peers_pruned as usize
    }

    pub fn stale_peer_names(&self) -> Vec<String> {
        self.peers
            .iter()
            .filter(|p| !p.health.is_active())
            .map(|p| p.name.clone())
            .collect()
    }
}

pub fn parse_status_args(args: &[String]) -> Result<StatusArgs, String> {
    let mut parsed = StatusArgs {
        hub_url: None,
        json: false,
        help: false,
    };
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-h" | "--help" => {
                parsed.help = true;
                return Ok(parsed);
            }
            "--json" => {
                parsed.json = true;
            }
            "--hub" => {
                idx += 1;
                let Some(val) = args.get(idx) else {
                    return Err("--hub requires a URL argument (e.g. http://127.0.0.1:7420)".into());
                };
                if val.starts_with('-') {
                    return Err("--hub requires a URL argument (e.g. http://127.0.0.1:7420)".into());
                }
                parse_http_url(val)?;
                parsed.hub_url = Some(val.clone());
            }
            _ if arg.starts_with("--hub=") => {
                let val = &arg["--hub=".len()..];
                if val.is_empty() {
                    return Err("--hub requires a URL argument (e.g. http://127.0.0.1:7420)".into());
                }
                parse_http_url(val)?;
                parsed.hub_url = Some(val.to_owned());
            }
            other => {
                return Err(format!(
                    "unknown argument for status: '{}'; usage: {STATUS_USAGE}",
                    sanitize_cell(other)
                ));
            }
        }
        idx += 1;
    }
    Ok(parsed)
}

pub fn parse_http_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("hub URL must not be empty".into());
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("hub URL must not contain whitespace or control characters".into());
    }
    let rest = if let Some(after) = trimmed.strip_prefix("http://") {
        after
    } else if trimmed.starts_with("https://") {
        return Err(
            "only plain http:// URLs are supported (use an Iroh loopback tunnel for remote hubs)"
                .into(),
        );
    } else {
        return Err("hub URL must start with http://".into());
    };

    let (authority, path_part) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err("hub URL is missing a host".into());
    }
    if authority.contains('@') {
        return Err("hub URL must not contain embedded credentials".into());
    }

    let (host, port, is_ipv6) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close) = after_open.find(']') else {
            return Err("invalid IPv6 host in hub URL".into());
        };
        let host = &after_open[..close];
        if host.is_empty() {
            return Err("empty IPv6 host in hub URL".into());
        }
        let remainder = &after_open[close + 1..];
        let port = if remainder.is_empty() {
            80
        } else if let Some(port_str) = remainder.strip_prefix(':') {
            parse_port(port_str)?
        } else {
            return Err("invalid port syntax in hub URL".into());
        };
        (host.to_owned(), port, true)
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return Err("invalid host:port in hub URL".into());
        }
        (host.to_owned(), parse_port(port_str)?, false)
    } else {
        (authority.to_owned(), 80, false)
    };

    let clean_path = path_part
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let health_path = if clean_path.is_empty() {
        "/health".to_owned()
    } else if clean_path.ends_with("/health") {
        clean_path.to_owned()
    } else {
        format!("{clean_path}/health")
    };

    let host_header = match (is_ipv6, port) {
        (true, 80) => format!("[{host}]"),
        (true, p) => format!("[{host}]:{p}"),
        (false, 80) => host.clone(),
        (false, p) => format!("{host}:{p}"),
    };

    Ok(ParsedHttpUrl {
        host,
        port,
        host_header,
        health_path,
    })
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let port = raw
        .parse::<u16>()
        .map_err(|_| "invalid port number in hub URL".to_owned())?;
    if port == 0 {
        return Err("port number must be greater than 0".into());
    }
    Ok(port)
}

pub fn fetch_health(hub_url: &str) -> Result<Value, String> {
    let parsed = parse_http_url(hub_url)?;
    let addrs: Vec<_> = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("failed to resolve {}: {e}", parsed.host_header))?
        .collect();
    if addrs.is_empty() {
        return Err(format!(
            "no socket addresses resolved for {}",
            parsed.host_header
        ));
    }

    let mut last_err = None;
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, HTTP_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let mut stream = match stream {
        Some(s) => s,
        None => {
            let reason = last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "connection failed".into());
            return Err(format!(
                "could not connect to hub at {}: {}",
                sanitize_cell(hub_url),
                sanitize_text(&reason)
            ));
        }
    };

    let _ = stream.set_read_timeout(Some(HTTP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_TIMEOUT));

    fetch_health_over_io(&mut stream, &parsed)
}

pub fn fetch_health_over_io<S: Read + IoWrite>(
    stream: &mut S,
    parsed: &ParsedHttpUrl,
) -> Result<Value, String> {
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\nUser-Agent: lts-fleet/0.1\r\n\r\n",
        parsed.health_path, parsed.host_header
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("failed to send /health request: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("failed to flush /health request: {e}"))?;

    let mut raw = Vec::new();
    stream
        .take((MAX_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| format!("failed to read /health response: {e}"))?;
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err("hub /health response exceeded 4 MiB safety limit".into());
    }

    let (status, body) = parse_http_response(&raw)?;
    if status != 200 {
        return Err(format!("hub /health returned HTTP {status}"));
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|e| format!("hub /health returned invalid JSON: {e}"))?;
    if !value.is_object() {
        return Err("hub /health JSON payload must be an object".into());
    }
    Ok(value)
}

pub fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let (header_bytes, body_bytes) = if let Some(pos) = find_subslice(raw, b"\r\n\r\n") {
        (&raw[..pos], &raw[pos + 4..])
    } else if let Some(pos) = find_subslice(raw, b"\n\n") {
        (&raw[..pos], &raw[pos + 2..])
    } else {
        return Err("malformed HTTP response: missing header terminator".into());
    };

    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|_| "malformed HTTP response: non-UTF-8 headers".to_owned())?;
    let mut lines = header_text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| "malformed HTTP response: missing status line".to_owned())?;
    let mut status_parts = status_line.split_whitespace();
    let version = status_parts
        .next()
        .ok_or_else(|| "malformed HTTP status line".to_owned())?;
    if !version.starts_with("HTTP/1.") {
        return Err(format!("unsupported HTTP version: {}", sanitize_cell(version)));
    }
    let code = status_parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| "malformed HTTP status code".to_owned())?;

    let mut is_chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && val
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("chunked"))
            {
                is_chunked = true;
            }
        }
    }

    let body = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    Ok((code, body))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = find_subslice(input, b"\r\n") else {
            return Err("malformed chunked response: missing chunk size terminator".into());
        };
        let size_line = std::str::from_utf8(&input[..crlf])
            .map_err(|_| "malformed chunked size header".to_owned())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| "invalid hex chunk size in HTTP response".to_owned())?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size + 2 || &input[size..size + 2] != b"\r\n" {
            return Err("truncated chunked HTTP response".into());
        }
        if out.len().saturating_add(size) > MAX_RESPONSE_BYTES {
            return Err("chunked HTTP response exceeded safety limit".into());
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    Ok(out)
}

pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    [
        "secret",
        "token",
        "api_key",
        "apikey",
        "password",
        "passwd",
        "private_key",
        "ticket",
        "authorization",
        "cookie",
        "credential",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn sanitize_text(input: &str) -> String {
    let mut out = sanitize_log_line(input);
    for marker in [
        "Basic ",
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
        "sk_live_",
        "ghs_",
        "xoxb-",
        "xoxp-",
        "AIza",
        "AKIA",
    ] {
        out = redact_after_marker(&out, marker);
    }
    redact_iroh_tickets(&out)
}

fn redact_after_marker(input: &str, marker: &str) -> String {
    let mut out = input.to_owned();
    let mut search_from = 0;
    while let Some(rel_pos) = out[search_from..].find(marker) {
        let start = search_from + rel_pos + marker.len();
        let end = out[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ']'))
            .map_or(out.len(), |i| start + i);
        if end > start && &out[start..end] != "[REDACTED]" {
            out.replace_range(start..end, "[REDACTED]");
            search_from = start + "[REDACTED]".len();
        } else {
            search_from = end;
        }
    }
    out
}

fn redact_iroh_tickets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let word = &input[start..i];
            let looks_like_ticket = (word.starts_with("endpoint") || word.starts_with("node"))
                && word.len() >= 50
                && word.len() <= 4096;
            if looks_like_ticket {
                out.push_str("[REDACTED_TICKET]");
            } else {
                out.push_str(word);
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

pub fn sanitize_cell(input: &str) -> String {
    let redacted = sanitize_text(input);
    let mut out = String::with_capacity(redacted.len());
    let mut chars = redacted.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Strip ANSI CSI sequences like ESC[...m
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for seq in chars.by_ref() {
                    if ('@'..='~').contains(&seq) {
                        break;
                    }
                }
            }
            continue;
        }
        if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.trim().to_owned()
}

pub fn sanitize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut clean = Map::new();
            for (k, v) in map {
                if is_sensitive_key(k) {
                    continue;
                }
                clean.insert(sanitize_text(k), sanitize_json(v));
            }
            Value::Object(clean)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_json).collect()),
        Value::String(s) => Value::String(sanitize_text(s)),
        other => other.clone(),
    }
}

pub fn build_status_report(health: &Value, hub_url: &str, now_secs: u64) -> StatusReport {
    let clean = sanitize_json(health);
    let hub = clean.get("hub").unwrap_or(&Value::Null);

    let ok = clean.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let version = clean
        .get("version")
        .and_then(Value::as_str)
        .map(sanitize_cell)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    let transport = clean
        .get("transport")
        .and_then(Value::as_str)
        .map(sanitize_cell)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    let hub_host = hub
        .get("host")
        .and_then(Value::as_str)
        .map(sanitize_cell)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());

    let hub_cpu_temp_c = extract_cpu_temp(hub);
    let hub_gpu_temp_c = extract_gpu_temp(hub);
    let hub_cpu_pct = extract_cpu_pct(hub);
    let hub_gpu_pct = extract_gpu_pct(hub);

    let queue_depth = value_as_u64(clean.get("public_queue_depth"))
        .or_else(|| value_as_u64(clean.get("queue_depth")));
    let pending_verifications = value_as_u64(clean.get("public_pending_verifications"));
    let ledger_length = value_as_u64(clean.get("ledger_length"));
    let ledger_head_sha256 = clean
        .get("ledger_head_sha256")
        .and_then(Value::as_str)
        .map(sanitize_cell)
        .filter(|s| !s.is_empty());
    let leases_issued = value_as_u64(clean.get("leases_issued"));
    let hits_count = value_as_u64(clean.get("hits_count"));
    let stale_peers_pruned = value_as_u64(clean.get("stale_peers_pruned")).unwrap_or(0);
    let public_nodes_online = value_as_u64(clean.get("public_nodes_online"));
    let public_nodes_registered = value_as_u64(clean.get("public_nodes_registered"));

    let cursors = extract_cursors(clean.get("cursors"));
    let peers = extract_peers(clean.get("peers"), now_secs);

    StatusReport {
        hub_url: sanitize_cell(hub_url),
        ok,
        version,
        transport,
        hub_host,
        hub_cpu_temp_c,
        hub_gpu_temp_c,
        hub_cpu_pct,
        hub_gpu_pct,
        queue_depth,
        pending_verifications,
        ledger_length,
        ledger_head_sha256,
        leases_issued,
        hits_count,
        stale_peers_pruned,
        public_nodes_online,
        public_nodes_registered,
        cursors,
        peers,
    }
}

pub fn format_status_json(health: &Value, hub_url: &str, now_secs: u64) -> Result<String, String> {
    let mut sanitized = sanitize_json(health);
    let report = build_status_report(&sanitized, hub_url, now_secs);
    if let Some(obj) = sanitized.as_object_mut() {
        obj.insert(
            "fleet_status".to_owned(),
            json!({
                "hub_url": report.hub_url,
                "active_peers": report.active_peer_count(),
                "stale_or_offline_peers": report.stale_or_offline_peer_count(),
                "stale_peers_pruned": report.stale_peers_pruned,
                "stale_threshold_seconds": STALE_PEER_THRESHOLD_SECS,
                "stale_peer_names": report.stale_peer_names(),
            }),
        );
    }
    serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("failed to serialize status JSON: {e}"))
}

pub fn format_status_table(report: &StatusReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "=== LeftAFewThingsOut Fleet Status ===");
    let _ = writeln!(out, "Hub URL         : {}", report.hub_url);
    let status_word = if report.ok { "OK" } else { "DEGRADED" };
    let _ = writeln!(
        out,
        "Hub Status      : {} (version: {}, transport: {}, host: {})",
        status_word, report.version, report.transport, report.hub_host
    );

    let cpu_summary = format_temp_and_pct(report.hub_cpu_temp_c, report.hub_cpu_pct);
    let gpu_summary = format_temp_and_pct(report.hub_gpu_temp_c, report.hub_gpu_pct);
    let _ = writeln!(out, "Hub Temps       : CPU {cpu_summary} | GPU {gpu_summary}");

    let queue_str = match (report.queue_depth, report.pending_verifications) {
        (Some(q), Some(p)) => format!("{} (pending verifications: {})", format_u64(q), format_u64(p)),
        (Some(q), None) => format_u64(q),
        (None, Some(p)) => format!("n/a (pending verifications: {})", format_u64(p)),
        (None, None) => "n/a".to_owned(),
    };
    let _ = writeln!(out, "Queue Depth     : {queue_str}");

    let ledger_len = report
        .ledger_length
        .map(format_u64)
        .unwrap_or_else(|| "n/a".to_owned());
    let ledger_head = report
        .ledger_head_sha256
        .as_deref()
        .map(abbreviate_hash)
        .unwrap_or_else(|| "n/a".to_owned());
    let _ = writeln!(
        out,
        "Ledger          : {ledger_len} entries (head: {ledger_head})"
    );

    let leases_str = match (report.leases_issued, report.hits_count) {
        (Some(l), Some(h)) => format!("{} (hits: {})", format_u64(l), format_u64(h)),
        (Some(l), None) => format_u64(l),
        (None, Some(h)) => format!("n/a (hits: {})", format_u64(h)),
        (None, None) => "n/a".to_owned(),
    };
    let _ = writeln!(out, "Leases Issued   : {leases_str}");

    let mut peers_line = format!(
        "{} active | {} stale/offline (>{}s)",
        report.active_peer_count(),
        report.stale_or_offline_peer_count(),
        STALE_PEER_THRESHOLD_SECS
    );
    if report.stale_peers_pruned > 0 {
        let _ = write!(peers_line, " [hub pruned: {}]", report.stale_peers_pruned);
    }
    if let (Some(online), Some(reg)) = (report.public_nodes_online, report.public_nodes_registered) {
        let _ = write!(peers_line, " | public nodes: {online}/{reg} online");
    }
    let _ = writeln!(out, "Peers Summary   : {peers_line}");

    let _ = writeln!(out);
    let _ = writeln!(out, "CURSORS");
    let cursor_rows: Vec<Vec<String>> = report
        .cursors
        .iter()
        .map(|(name, val)| {
            vec![
                name.clone(),
                val.clone().unwrap_or_else(|| "n/a".to_owned()),
            ]
        })
        .collect();
    write_ascii_table(&mut out, &["Cursor", "Position"], &cursor_rows);

    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "PEERS (stale threshold: >{}s)",
        STALE_PEER_THRESHOLD_SECS
    );
    if report.peers.is_empty() {
        let _ = writeln!(out, "(no peers reported)");
    } else {
        let peer_rows: Vec<Vec<String>> = report
            .peers
            .iter()
            .map(|p| {
                vec![
                    p.name.clone(),
                    p.health.label().to_owned(),
                    p.age_secs
                        .map(|a| format!("{a}s"))
                        .unwrap_or_else(|| "n/a".to_owned()),
                    p.reported_status.clone(),
                    format_temp(p.cpu_temp_c),
                    format_temp(p.gpu_temp_c),
                    format_pct(p.cpu_pct),
                    format_pct(p.gpu_pct),
                ]
            })
            .collect();
        write_ascii_table(
            &mut out,
            &[
                "Peer", "Health", "Age", "Status", "CPU Temp", "GPU Temp", "CPU %", "GPU %",
            ],
            &peer_rows,
        );
    }

    out
}

pub fn run_status(args: &StatusArgs) -> Result<(), Box<dyn std::error::Error>> {
    if args.help {
        println!("{STATUS_USAGE}");
        return Ok(());
    }
    let hub_url = args.resolved_hub_url();
    let health = fetch_health(&hub_url)?;
    let now_secs = health
        .get("hub")
        .and_then(|h| h.get("ts"))
        .and_then(Value::as_u64)
        .unwrap_or_else(current_unix_secs);
    if args.json {
        println!("{}", format_status_json(&health, &hub_url, now_secs)?);
    } else {
        let report = build_status_report(&health, &hub_url, now_secs);
        print!("{}", format_status_table(&report));
    }
    Ok(())
}

pub fn classify_peer_health(peer: &Value, age_secs: Option<u64>) -> PeerHealth {
    let status_lower = peer
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if status_lower == "offline" {
        return PeerHealth::Offline;
    }
    if peer.get("stale").and_then(Value::as_bool) == Some(true) || status_lower == "stale" {
        return PeerHealth::Stale;
    }
    if age_secs.is_some_and(|age| age > STALE_PEER_THRESHOLD_SECS) {
        return PeerHealth::Stale;
    }
    PeerHealth::Active
}

fn peer_age_secs(peer: &Value, now_secs: u64) -> Option<u64> {
    if let Some(age) = value_as_u64(peer.get("age_seconds")) {
        return Some(age);
    }
    value_as_u64(peer.get("last_seen")).map(|ts| now_secs.saturating_sub(ts))
}

fn extract_peers(peers_val: Option<&Value>, now_secs: u64) -> Vec<PeerStatus> {
    let mut collected = Vec::new();
    match peers_val {
        Some(Value::Object(map)) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            for (key, val) in sorted {
                let fallback_name = val
                    .get("peer")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let raw_name = if key.trim().is_empty() {
                    fallback_name
                } else {
                    key.as_str()
                };
                collected.push(parse_peer_entry(raw_name, val, now_secs));
            }
        }
        Some(Value::Array(items)) => {
            for val in items {
                let raw_name = val
                    .get("peer")
                    .or_else(|| val.get("name"))
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                collected.push(parse_peer_entry(raw_name, val, now_secs));
            }
            collected.sort_by(|a, b| a.name.cmp(&b.name));
        }
        _ => {}
    }
    collected
}

fn parse_peer_entry(raw_name: &str, val: &Value, now_secs: u64) -> PeerStatus {
    let age_secs = peer_age_secs(val, now_secs);
    let health = classify_peer_health(val, age_secs);
    let reported_status = val
        .get("status")
        .and_then(Value::as_str)
        .map(sanitize_cell)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    PeerStatus {
        name: sanitize_cell(raw_name),
        health,
        age_secs,
        reported_status,
        cpu_temp_c: extract_cpu_temp(val),
        gpu_temp_c: extract_gpu_temp(val),
        cpu_pct: extract_cpu_pct(val),
        gpu_pct: extract_gpu_pct(val),
    }
}

fn extract_cursors(cursors_val: Option<&Value>) -> Vec<(String, Option<String>)> {
    let obj = cursors_val.and_then(Value::as_object);
    let mut out = Vec::new();
    for name in PRIMARY_CURSORS {
        let formatted = obj.and_then(|m| m.get(name)).and_then(format_cursor_value);
        out.push((name.to_owned(), formatted));
    }
    if let Some(map) = obj {
        let mut extras: Vec<(&String, &Value)> = map
            .iter()
            .filter(|(k, _)| !PRIMARY_CURSORS.contains(&k.as_str()))
            .collect();
        extras.sort_by_key(|(a, _)| *a);
        for (k, v) in extras {
            out.push((sanitize_cell(k), format_cursor_value(v)));
        }
    }
    out
}

fn format_cursor_value(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Some(format_u64(u))
            } else if let Some(i) = n.as_i64() {
                if i < 0 {
                    Some(format!("-{}", format_u64(i.unsigned_abs())))
                } else {
                    Some(format_u64(i as u64))
                }
            } else {
                Some(n.to_string())
            }
        }
        Value::String(s) => {
            let clean = sanitize_cell(s);
            if clean.is_empty() {
                None
            } else {
                Some(clean)
            }
        }
        other => Some(sanitize_cell(&other.to_string())),
    }
}

fn extract_cpu_temp(obj: &Value) -> Option<f64> {
    first_finite_f64(
        obj,
        &["cpu_celsius", "package_celsius", "cpu_temp_c", "temp_c"],
    )
}

fn extract_gpu_temp(obj: &Value) -> Option<f64> {
    first_finite_f64(obj, &["gpu_celsius", "gpu_temp_c"])
}

fn extract_cpu_pct(obj: &Value) -> Option<f64> {
    first_finite_f64(obj, &["cpu_busy_pct", "cpu_pct"])
}

fn extract_gpu_pct(obj: &Value) -> Option<f64> {
    first_finite_f64(obj, &["gpu_pct"])
}

fn first_finite_f64(obj: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_f64) {
            if n.is_finite() {
                return Some(n);
            }
        }
    }
    None
}

fn value_as_u64(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(i) = v.as_i64() {
        return u64::try_from(i).ok();
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f <= u64::MAX as f64 {
            return Some(f.round() as u64);
        }
    }
    None
}

fn format_temp(temp: Option<f64>) -> String {
    match temp {
        Some(t) => format!("{t:.1}C"),
        None => "n/a".to_owned(),
    }
}

fn format_pct(pct: Option<f64>) -> String {
    match pct {
        Some(p) => format!("{p:.1}%"),
        None => "n/a".to_owned(),
    }
}

fn format_temp_and_pct(temp: Option<f64>, pct: Option<f64>) -> String {
    match (temp, pct) {
        (Some(t), Some(p)) => format!("{t:.1}C ({p:.1}%)"),
        (Some(t), None) => format!("{t:.1}C"),
        (None, Some(p)) => format!("n/a ({p:.1}%)"),
        (None, None) => "n/a".to_owned(),
    }
}

fn abbreviate_hash(hash: &str) -> String {
    if hash.len() > 16 {
        format!("{}...", &hash[..16])
    } else {
        hash.to_owned()
    }
}

pub fn format_u64(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn write_ascii_table(out: &mut String, headers: &[&str], rows: &[Vec<String>]) {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(cols) {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    let write_border = |out: &mut String| {
        out.push('+');
        for w in &widths {
            for _ in 0..(*w + 2) {
                out.push('-');
            }
            out.push('+');
        }
        out.push('\n');
    };

    write_border(out);
    out.push('|');
    for (i, header) in headers.iter().enumerate() {
        let _ = write!(out, " {:width$} |", header, width = widths[i]);
    }
    out.push('\n');
    write_border(out);

    for row in rows {
        out.push('|');
        for (i, width) in widths.iter().enumerate() {
            let cell = row.get(i).map(String::as_str).unwrap_or("");
            let _ = write!(out, " {:width$} |", cell, width = *width);
        }
        out.push('\n');
    }
    write_border(out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    struct MockHttpStream {
        written: Vec<u8>,
        response: io::Cursor<Vec<u8>>,
    }

    impl MockHttpStream {
        fn new(response: impl Into<Vec<u8>>) -> Self {
            Self {
                written: Vec::new(),
                response: io::Cursor::new(response.into()),
            }
        }

        fn request_text(&self) -> String {
            String::from_utf8_lossy(&self.written).into_owned()
        }
    }

    impl Read for MockHttpStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.response.read(buf)
        }
    }

    impl IoWrite for MockHttpStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn sample_health(now_secs: u64) -> Value {
        json!({
            "ok": true,
            "version": "3.1",
            "transport": "iroh-quic-dumbpipe",
            "security_boundary": "Zero-credential worker hub",
            "hub": {
                "host": "hub-primary",
                "ts": now_secs,
                "package_celsius": 68.5,
                "gpu_celsius": 72.0,
                "cpu_pct": 45.2,
                "gpu_pct": 80.0
            },
            "peers": {
                "macbook-m2-max": {
                    "peer": "macbook-m2-max",
                    "status": "computing",
                    "package_celsius": 62.0,
                    "gpu_celsius": 54.0,
                    "cpu_busy_pct": 32.1,
                    "gpu_pct": 75.0,
                    "last_seen": now_secs - 10
                },
                "stale-box": {
                    "peer": "stale-box",
                    "status": "iroh_worker",
                    "package_celsius": 71.5,
                    "cpu_busy_pct": 12.0,
                    "last_seen": now_secs - 420
                },
                "offline-box": {
                    "peer": "offline-box",
                    "status": "offline",
                    "last_seen": now_secs - 5
                }
            },
            "stale_peers_pruned": 1,
            "public_nodes_online": 2,
            "public_nodes_registered": 5,
            "public_queue_depth": 42,
            "public_pending_verifications": 3,
            "ledger_length": 17,
            "ledger_head_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "cursors": {
                "oeis-a085053": 60_000_000_000_u64,
                "oeis-a000215": 60_000_000_001_u64,
                "euler-sextic-f": 30_000_u64
            },
            "leases_issued": 128,
            "hits_count": 4
        })
    }

    #[test]
    fn formats_status_table_with_all_required_fields() {
        let now = 1_735_790_000;
        let health = sample_health(now);
        let report = build_status_report(&health, DEFAULT_HUB_URL, now);
        let table = format_status_table(&report);

        assert!(table.contains("version: 3.1"));
        assert!(table.contains("Hub Status      : OK"));
        assert!(table.contains("CPU 68.5C (45.2%) | GPU 72.0C (80.0%)"));
        assert!(table.contains("Queue Depth     : 42 (pending verifications: 3)"));
        assert!(table.contains("Ledger          : 17 entries (head: 0123456789abcdef...)"));
        assert!(table.contains("Leases Issued   : 128 (hits: 4)"));
        assert!(table.contains("1 active | 3 stale/offline (>300s) [hub pruned: 1]"));
        assert!(table.contains("public nodes: 2/5 online"));

        // Active numerical cursors
        assert!(table.contains("oeis-a085053"));
        assert!(table.contains("60,000,000,000"));
        assert!(table.contains("oeis-a000215"));
        assert!(table.contains("60,000,000,001"));
        assert!(table.contains("euler-sextic-f"));
        assert!(table.contains("30,000"));

        // Peer rows & states
        assert!(table.contains("macbook-m2-max"));
        assert!(table.contains("ACTIVE"));
        assert!(table.contains("62.0C"));
        assert!(table.contains("54.0C"));
        assert!(table.contains("stale-box"));
        assert!(table.contains("STALE (>300s)"));
        assert!(table.contains("420s"));
        assert!(table.contains("offline-box"));
        assert!(table.contains("OFFLINE"));
    }

    #[test]
    fn formats_sparse_health_gracefully() {
        let report = build_status_report(&json!({"ok": false}), DEFAULT_HUB_URL, 1000);
        let table = format_status_table(&report);

        assert!(table.contains("Hub Status      : DEGRADED"));
        assert!(table.contains("Queue Depth     : n/a"));
        assert!(table.contains("Ledger          : n/a entries (head: n/a)"));
        assert!(table.contains("Leases Issued   : n/a"));
        assert!(table.contains("oeis-a085053"));
        assert!(table.contains("oeis-a000215"));
        assert!(table.contains("euler-sextic-f"));
        assert!(table.contains("(no peers reported)"));
    }

    #[test]
    fn detects_stale_peers_at_exact_300s_boundary() {
        let now = 10_000;
        let health = json!({
            "ok": true,
            "peers": {
                "edge-active": { "status": "computing", "last_seen": now - 300 },
                "edge-stale": { "status": "computing", "last_seen": now - 301 },
                "flag-stale": { "status": "computing", "stale": true, "last_seen": now - 5 },
                "explicit-offline": { "status": "offline", "last_seen": now - 1 },
                "direct-age-stale": { "status": "computing", "age_seconds": 600 }
            },
            "stale_peers_pruned": 2
        });

        let report = build_status_report(&health, DEFAULT_HUB_URL, now);
        assert_eq!(report.active_peer_count(), 1);
        // 4 stale/offline in peers + 2 pruned by hub = 6
        assert_eq!(report.stale_or_offline_peer_count(), 6);

        let by_name: BTreeMap<&str, PeerHealth> = report
            .peers
            .iter()
            .map(|p| (p.name.as_str(), p.health))
            .collect();
        assert_eq!(by_name.get("edge-active"), Some(&PeerHealth::Active));
        assert_eq!(by_name.get("edge-stale"), Some(&PeerHealth::Stale));
        assert_eq!(by_name.get("flag-stale"), Some(&PeerHealth::Stale));
        assert_eq!(by_name.get("explicit-offline"), Some(&PeerHealth::Offline));
        assert_eq!(by_name.get("direct-age-stale"), Some(&PeerHealth::Stale));
    }

    #[test]
    fn parses_status_cli_arguments_and_rejects_bad_flags() {
        let args = |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_owned()).collect() };

        assert_eq!(
            parse_status_args(&args(&[])),
            Ok(StatusArgs {
                hub_url: None,
                json: false,
                help: false,
            })
        );
        assert_eq!(
            parse_status_args(&args(&["--json"])),
            Ok(StatusArgs {
                hub_url: None,
                json: true,
                help: false,
            })
        );
        assert_eq!(
            parse_status_args(&args(&["--hub", "http://127.0.0.1:7420", "--json"])),
            Ok(StatusArgs {
                hub_url: Some("http://127.0.0.1:7420".into()),
                json: true,
                help: false,
            })
        );
        assert_eq!(
            parse_status_args(&args(&["--json", "--hub=http://[::1]:7420"])),
            Ok(StatusArgs {
                hub_url: Some("http://[::1]:7420".into()),
                json: true,
                help: false,
            })
        );
        assert!(parse_status_args(&args(&["--help"])).unwrap().help);

        // Error cases
        assert!(parse_status_args(&args(&["--hub"])).is_err());
        assert!(parse_status_args(&args(&["--hub", "--json"])).is_err());
        assert!(parse_status_args(&args(&["--hub="])).is_err());
        assert!(parse_status_args(&args(&["--hub", "https://example.com"])).is_err());
        assert!(parse_status_args(&args(&["--hub", "http://user:pass@127.0.0.1:7420"])).is_err());
        assert!(
            parse_status_args(&args(&["--hub", "http://127.0.0.1:7420\r\nX-Injected: 1"])).is_err()
        );
        assert!(parse_status_args(&args(&["--bogus"])).is_err());
    }

    #[test]
    fn redacts_secrets_tickets_and_tokens_from_table_and_json_output() {
        let fake_ticket = format!("endpoint{}", "a1b2c3d4e5".repeat(7));
        let fake_node_ticket = format!("node{}", "z9y8x7w6v5".repeat(7));
        let fake_openrouter = concat!("sk-or-v1-", "supersecretkeyvalue999999");
        let fake_gh = concat!("ghp_", "secretgithubtoken1234567890");
        let fake_bearer = "very-secret-bearer-token-42";
        let fake_coord_secret = "coordinator-master-secret-xyz";
        let ledger_head = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

        let now = 2_000_000;
        let poisoned = json!({
            "ok": true,
            "version": "3.1",
            "security_boundary": "Zero-credential worker hub",
            "coordinator_secret": fake_coord_secret,
            "api_key": fake_openrouter,
            "iroh_ticket": fake_ticket,
            "ledger_length": 5,
            "ledger_head_sha256": ledger_head,
            "hub": {
                "host": format!("hub-1 \x1b[31mBearer {fake_bearer}\x1b[0m"),
                "ts": now,
                "token_hash": "deadbeefsecret"
            },
            "peers": {
                "peer-alpha": {
                    "status": format!("ok {fake_ticket} {fake_node_ticket} {fake_openrouter} {fake_gh}"),
                    "node_token": "secret-node-token-999",
                    "last_seen": now - 15
                }
            }
        });

        let report = build_status_report(&poisoned, DEFAULT_HUB_URL, now);
        let table = format_status_table(&report);
        let json_out = format_status_json(&poisoned, DEFAULT_HUB_URL, now).unwrap();

        for output in [&table, &json_out] {
            assert!(!output.contains(&fake_ticket), "leaked endpoint ticket");
            assert!(!output.contains(&fake_node_ticket), "leaked node ticket");
            assert!(!output.contains("supersecretkeyvalue999999"), "leaked OpenRouter key");
            assert!(!output.contains("secretgithubtoken1234567890"), "leaked GitHub token");
            assert!(!output.contains(fake_bearer), "leaked Bearer token");
            assert!(!output.contains(fake_coord_secret), "leaked coordinator secret");
            assert!(!output.contains("secret-node-token-999"), "leaked node token");
            assert!(!output.contains("deadbeefsecret"), "leaked token_hash");
        }

        // ANSI escape stripped in table cells
        assert!(!table.contains('\x1b'));
        // Public fields preserved
        assert!(table.contains("abcdef0123456789..."));
        assert!(json_out.contains(ledger_head));
        assert!(json_out.contains("Zero-credential worker hub"));
        assert!(json_out.contains("\"fleet_status\""));
    }

    #[test]
    fn fetch_health_handles_standard_chunked_and_error_http_responses() {
        let parsed = parse_http_url("http://127.0.0.1:7420").unwrap();

        // 1. Standard Content-Length 200 response
        let body = r#"{"ok":true,"version":"3.1","leases_issued":9}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let mut mock = MockHttpStream::new(resp.into_bytes());
        let val = fetch_health_over_io(&mut mock, &parsed).unwrap();
        assert!(mock.request_text().starts_with("GET /health HTTP/1.1\r\nHost: 127.0.0.1:7420\r\n"));
        assert_eq!(val["ok"], json!(true));
        assert_eq!(val["version"], json!("3.1"));
        assert_eq!(val["leases_issued"], json!(9));

        // 2. Chunked Transfer-Encoding 200 response
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
                        b\r\n{\"ok\":true,\r\n\
                        10\r\n\"version\":\"3.1\"}\r\n\
                        0\r\n\r\n";
        let mut mock = MockHttpStream::new(chunked.to_vec());
        let val = fetch_health_over_io(&mut mock, &parsed).unwrap();
        assert_eq!(val["ok"], json!(true));
        assert_eq!(val["version"], json!("3.1"));

        // 3. Non-200 HTTP response
        let err_resp = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let mut mock = MockHttpStream::new(err_resp.to_vec());
        let err = fetch_health_over_io(&mut mock, &parsed).unwrap_err();
        assert!(err.contains("503"), "unexpected error: {err}");

        // 4. Prefixed base URL normalizes to <prefix>/health
        let prefixed = parse_http_url("http://localhost:8080/api/v1/").unwrap();
        assert_eq!(prefixed.health_path, "/api/v1/health");
        assert_eq!(prefixed.host_header, "localhost:8080");
    }
}

