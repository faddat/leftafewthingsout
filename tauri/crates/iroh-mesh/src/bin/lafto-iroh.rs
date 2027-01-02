//! `lafto-iroh` — in-repo replacement for the `dumbpipe` binary used by `join.bash` /
//! `iroh_mesh.sh`, wire-compatible with the hub's existing deployment.
//!
//! ```text
//!   lafto-iroh ticket [--secret-file ~/.config/leftafewthingsout/hub_iroh_secret.key]
//!   lafto-iroh listen-tcp --host 127.0.0.1:7420            # gateway on the coordinator
//!   lafto-iroh connect-tcp <ticket> --addr 127.0.0.1:7420  # tunnel on a worker / desktop
//!   lafto-iroh connect-tcp @/private/path/hub.ticket     # avoids ticket in argv/history
//!   lafto-iroh http <ticket> GET /public/info              # one request over the mesh
//!   lafto-iroh probe <ticket> [--json]                     # transport diagnostics (direct/relay, RTT, addr)
//!   lafto-iroh info <ticket>                                # decode (redacted) a ticket
//! ```
//!
//! Identity: `IROH_SECRET` env var (64-hex or z32) or `--secret-file`; a missing file is
//! created with mode 0600 so the node's ticket stays stable across restarts.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use iroh_mesh::http::{http_request_on, IrohHttpRequest, WireMode};
use iroh_mesh::node::{load_or_create_secret, MeshNode, TransportDiagnostics, TransportKind};
use iroh_mesh::ticket::{parse_ticket, redact};
use iroh_mesh::tunnel::{serve_gateway, TcpTunnel, DEFAULT_HUB_TARGET, DEFAULT_TUNNEL_BIND};
use iroh_mesh::{DUMBPIPE_ALPN, LAFTO_HUB_ALPN};
use tokio_util::sync::CancellationToken;

#[derive(Parser, Debug)]
#[command(
    name = "lafto-iroh",
    version,
    about = "leftafewthingsout Iroh QUIC mesh (dumbpipe v0.40 compatible)"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum ModeArg {
    /// Native ALPN `/lafto/hub/1`, stream-per-request (default; also what `listen-tcp` speaks)
    Lafto,
    /// ALPN `DUMBPIPEV0` + `hello` handshake, one QUIC connection per request
    Dumbpipe,
}

impl From<ModeArg> for WireMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Lafto => WireMode::Lafto,
            ModeArg::Dumbpipe => WireMode::Dumbpipe,
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum ListenAlpn {
    /// `/lafto/hub/1` + `DUMBPIPEV0` (default: accepts the Tauri app and legacy dumbpipe clients)
    Both,
    Lafto,
    Dumbpipe,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Bind a gateway endpoint and print its `endpoint…` ticket (stable with a persistent key)
    Ticket {
        #[arg(
            long,
            help = "File holding the 64-hex identity (created with 0600 if missing)"
        )]
        secret_file: Option<PathBuf>,
        /// Do not wait for relay/address discovery before minting
        #[arg(long)]
        no_wait: bool,
        /// Print machine-readable JSON instead of prose
        #[arg(long)]
        json: bool,
    },
    /// Perform exactly one HTTP request over the mesh and print the response
    Http {
        /// `endpoint…` ticket or @FILE of the hub gateway
        ticket: String,
        #[arg(long = "mode", value_enum, default_value_t = ModeArg::Lafto, help = "Wire mode: `lafto` for our gateway, `dumbpipe` for a running dumbpipe listener")]
        mode: ModeArg,
        method: String,
        /// Path with optional query, e.g. `/public/info`
        path: String,
        /// JSON body (implies content-type: application/json)
        #[arg(long)]
        body: Option<String>,
        /// Bearer token (the hub's `lafto_…` node token; never an LLM key)
        #[arg(long)]
        bearer: Option<String>,
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// Probe connectivity to a hub ticket and print transport diagnostics (direct vs relay, RTT, remote addr)
    #[command(visible_aliases = ["diag", "diagnostics"])]
    Probe {
        /// Endpoint ticket or @FILE; prefer a private 0600 file to keep tickets out of argv.
        ticket: String,
        #[arg(long = "mode", value_enum, default_value_t = ModeArg::Lafto)]
        mode: ModeArg,
        #[arg(long, default_value_t = 15)]
        timeout: u64,
        /// Print machine-readable JSON instead of prose
        #[arg(long)]
        json: bool,
    },
    /// Local TCP listener → Iroh stream per connection (replaces `dumbpipe connect-tcp`)
    ConnectTcp {
        /// Endpoint ticket or @FILE; prefer a private 0600 file to keep tickets out of argv.
        ticket: String,
        #[arg(long, default_value = DEFAULT_TUNNEL_BIND)]
        addr: String,
        #[arg(long, value_enum, default_value_t = ModeArg::Lafto)]
        mode: ModeArg,
    },
    /// Iroh gateway → local hub TCP target (replaces `dumbpipe listen-tcp`)
    ListenTcp {
        #[arg(long, default_value = DEFAULT_HUB_TARGET)]
        host: String,
        #[arg(long)]
        secret_file: Option<PathBuf>,
        /// Which ALPNs to accept
        #[arg(long, value_enum, default_value_t = ListenAlpn::Both)]
        alpn: ListenAlpn,
        /// Print `{"ticket":…,"endpoint_id":…}` as the last line for scripts
        #[arg(long)]
        json: bool,
    },
    /// Decode a ticket (id, relay URLs, IPs) without connecting
    Info {
        /// Endpoint ticket or @FILE; prefer a private 0600 file to keep tickets out of argv.
        ticket: String,
    },
}

/// Structured, secret-free probe report surfacing [`TransportDiagnostics`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct ProbeReport {
    ticket: String,
    alpn: String,
    connect_ms: u64,
    #[serde(flatten)]
    diagnostics: TransportDiagnostics,
}

impl ProbeReport {
    fn from_probe(
        ticket: &iroh_tickets::endpoint::EndpointTicket,
        alpn: String,
        connect_ms: u64,
        diagnostics: TransportDiagnostics,
    ) -> Self {
        Self {
            ticket: redact(&ticket.to_string()),
            alpn,
            connect_ms,
            diagnostics,
        }
    }
}

fn transport_kind_label(kind: TransportKind) -> &'static str {
    match kind {
        TransportKind::Direct => "direct",
        TransportKind::Relay => "relay",
        TransportKind::Custom => "custom",
        TransportKind::Unknown => "unknown",
    }
}

/// One-line diagnostics summary suitable for stderr status lines (never includes raw tickets or secrets).
fn format_diagnostics_summary(diag: &TransportDiagnostics) -> String {
    let transport = transport_kind_label(diag.transport);
    let rtt = match diag.rtt_ms {
        Some(ms) => format!("{ms}ms"),
        None => "n/a".to_string(),
    };
    let remote = diag.remote_addr.as_deref().unwrap_or("unknown");
    if diag.reconnect_count > 0 {
        format!(
            "transport={transport} rtt={rtt} remote={remote} reconnects={}",
            diag.reconnect_count
        )
    } else {
        format!("transport={transport} rtt={rtt} remote={remote}")
    }
}

fn format_probe_human(report: &ProbeReport) -> String {
    let diag = &report.diagnostics;
    let transport = transport_kind_label(diag.transport);
    let rtt = match diag.rtt_ms {
        Some(ms) => format!("{ms} ms"),
        None => "n/a".to_string(),
    };
    let remote_addr = diag.remote_addr.as_deref().unwrap_or("unknown");
    let remote_id = diag.remote_id.as_deref().unwrap_or("unknown");
    format!(
        "Ticket     : {}\nRemoteId   : {}\nALPN       : {}\nTransport  : {} (direct={}, relay={})\nRTT        : {}\nRemoteAddr : {}\nConnect    : {} ms\nReconnects : {}",
        report.ticket,
        remote_id,
        report.alpn,
        transport,
        diag.is_direct,
        diag.is_relay,
        rtt,
        remote_addr,
        report.connect_ms,
        diag.reconnect_count,
    )
}

fn format_probe_json(report: &ProbeReport) -> serde_json::Result<String> {
    serde_json::to_string_pretty(report)
}

fn format_ticket_info_json(
    ticket: &iroh_tickets::endpoint::EndpointTicket,
) -> serde_json::Result<String> {
    let addr = ticket.endpoint_addr();
    serde_json::to_string_pretty(&serde_json::json!({
        "ticket": redact(&ticket.to_string()),
        "endpoint_id": data_encoding::HEXLOWER.encode(addr.id.as_bytes()),
        "relay_urls": iroh_mesh::ticket::relay_urls(ticket),
        "ip_addrs": iroh_mesh::ticket::ip_addrs(ticket)
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>(),
    }))
}

fn ctrl_c_token() -> CancellationToken {
    let token = CancellationToken::new();
    let t = token.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        t.cancel();
    });
    token
}

/// Resolve file input before creating an endpoint. Errors never echo file contents.
fn connect_ticket(value: &str) -> anyhow::Result<iroh_tickets::endpoint::EndpointTicket> {
    let text = if let Some(path) = value.strip_prefix('@') {
        read_private_ticket(path)?
    } else {
        value.to_owned()
    };
    parse_ticket(&text).map_err(|_| anyhow::anyhow!("invalid endpoint ticket (details withheld)"))
}

fn read_private_ticket(path: &str) -> anyhow::Result<String> {
    let rejected = || {
        anyhow::anyhow!("ticket file must be a nonempty UTF-8 regular file with mode 0600, one hard link, no symlink, and at most 16 KiB")
    };
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
    {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        // O_NOFOLLOW prevents final-component link substitution. O_NONBLOCK
        // prevents a swapped FIFO/device from hanging before metadata checks.
        #[cfg(target_os = "linux")]
        let flags = 0x20000 | 0x800;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let flags = 0x100 | 0x4;
        let valid = |m: &std::fs::Metadata| {
            m.is_file() && m.mode() & 0o7777 == 0o600 && m.nlink() == 1 && m.len() <= 16384
        };
        let before = std::fs::symlink_metadata(path).map_err(|_| rejected())?;
        if !valid(&before) {
            return Err(rejected());
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .map_err(|_| rejected())?;
        let opened = file.metadata().map_err(|_| rejected())?;
        if !valid(&opened) || opened.ino() != before.ino() || opened.dev() != before.dev() {
            return Err(rejected());
        }
        let mut text = String::new();
        file.take(16385)
            .read_to_string(&mut text)
            .map_err(|_| rejected())?;
        if text.len() > 16384 || text.trim().is_empty() {
            return Err(rejected());
        }
        Ok(text)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios")))]
    {
        let _ = (path, rejected);
        anyhow::bail!("@FILE ticket loading requires a supported Unix platform (Linux/macOS/iOS)")
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let args = Args::parse();
    match args.command {
        Command::Ticket {
            secret_file,
            no_wait,
            json,
        } => {
            let secret = load_or_create_secret(secret_file.as_deref())?;
            let node = MeshNode::bind_gateway(secret).await?;
            if !no_wait && !node.wait_online().await {
                eprintln!(
                    "Warning: could not reach the home relay within 5s (ticket may be direct-only)"
                );
            }
            let ticket = node.ticket();
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ticket": ticket.to_string(), "endpoint_id": node.id_hex(), "alpns": [String::from_utf8_lossy(LAFTO_HUB_ALPN), String::from_utf8_lossy(DUMBPIPE_ALPN)]})
                );
            } else {
                println!("EndpointId : {}", node.id_hex());
                println!("Ticket     : {ticket}");
                println!(
                    "ALPNs      : {} {}",
                    String::from_utf8_lossy(LAFTO_HUB_ALPN),
                    String::from_utf8_lossy(DUMBPIPE_ALPN)
                );
            }
            node.close().await;
        }
        Command::Http {
            ticket,
            mode,
            method,
            path,
            body,
            bearer,
            timeout,
        } => {
            let ticket = connect_ticket(&ticket)?;
            let wire_mode: WireMode = mode.into();
            let mut req = match body {
                Some(json) => IrohHttpRequest::json(
                    method.to_uppercase(),
                    path,
                    &serde_json::from_str(&json)?,
                ),
                None => IrohHttpRequest::new(method.to_uppercase(), path),
            };
            if let Some(token) = bearer {
                req = req.bearer(&token);
            }
            // Reject invalid HTTP framing before binding an endpoint or opening a connection.
            let _ = req.to_wire()?;
            let secret = load_or_create_secret(None)?;
            let node = MeshNode::bind_client(secret).await?;
            let started = std::time::Instant::now();
            let total_timeout = Duration::from_secs(timeout);
            let conn = match tokio::time::timeout(
                total_timeout,
                node.endpoint()
                    .connect(ticket.endpoint_addr().clone(), wire_mode.alpn()),
            )
            .await
            {
                Ok(Ok(conn)) => conn,
                Ok(Err(err)) => {
                    node.close().await;
                    return Err(err.into());
                }
                Err(_) => {
                    node.close().await;
                    anyhow::bail!("timed out after {timeout}s waiting for the hub over Iroh");
                }
            };
            let remaining = match total_timeout.checked_sub(started.elapsed()) {
                Some(rem) if !rem.is_zero() => rem,
                _ => {
                    conn.close(0u8.into(), b"timeout");
                    node.close().await;
                    anyhow::bail!("timed out after {timeout}s waiting for the hub over Iroh");
                }
            };
            let resp_res = http_request_on(&conn, &req, wire_mode, remaining).await;
            let diag = node.connection_diagnostics(&conn, 0);
            conn.close(0u8.into(), b"done");
            node.close().await;
            let mut resp = resp_res?;
            resp.elapsed_ms = started.elapsed().as_millis() as u64;
            eprintln!(
                "< {} {} ({} bytes, {} ms, alpn {}, {})",
                resp.status,
                resp.reason,
                resp.body.len(),
                resp.elapsed_ms,
                resp.alpn,
                format_diagnostics_summary(&diag),
            );
            println!("{}", resp.text());
            if !resp.is_ok() {
                std::process::exit(2);
            }
        }
        Command::Probe {
            ticket,
            mode,
            timeout,
            json,
        } => {
            let ticket = connect_ticket(&ticket)?;
            let wire_mode: WireMode = mode.into();
            let secret = load_or_create_secret(None)?;
            let node = MeshNode::bind_client(secret).await?;
            let started = std::time::Instant::now();
            let conn = match tokio::time::timeout(
                Duration::from_secs(timeout),
                node.endpoint()
                    .connect(ticket.endpoint_addr().clone(), wire_mode.alpn()),
            )
            .await
            {
                Ok(Ok(conn)) => conn,
                Ok(Err(err)) => {
                    node.close().await;
                    return Err(err.into());
                }
                Err(_) => {
                    node.close().await;
                    anyhow::bail!("probe timed out after {timeout}s");
                }
            };
            let connect_ms = started.elapsed().as_millis() as u64;
            let diag = node.connection_diagnostics(&conn, 0);
            let alpn = String::from_utf8_lossy(conn.alpn()).into_owned();
            conn.close(0u8.into(), b"probe");
            node.close().await;
            let report = ProbeReport::from_probe(&ticket, alpn, connect_ms, diag);
            if json {
                println!("{}", format_probe_json(&report)?);
            } else {
                println!("{}", format_probe_human(&report));
            }
        }
        Command::ConnectTcp { ticket, addr, mode } => {
            let ticket = connect_ticket(&ticket)?;
            let secret = load_or_create_secret(None)?;
            let node = MeshNode::bind_client(secret).await?;
            let tunnel =
                TcpTunnel::bind(node.endpoint().clone(), &ticket, &addr, mode.into()).await?;
            let diag_handle = tunnel.diagnostics_handle();
            eprintln!(
                "lafto-iroh: tunneling {} -> hub {} over Iroh QUIC (Ctrl-C to stop)",
                tunnel.local_addr()?,
                redact(&ticket.to_string())
            );
            let token = ctrl_c_token();
            tunnel.serve(token).await?;
            let final_diag = diag_handle.snapshot();
            eprintln!(
                "lafto-iroh: tunnel stopped ({})",
                format_diagnostics_summary(&final_diag)
            );
            node.close().await;
        }
        Command::ListenTcp {
            host,
            secret_file,
            alpn,
            json,
        } => {
            let secret = load_or_create_secret(secret_file.as_deref())?;
            let alpns: Vec<Vec<u8>> = match alpn {
                ListenAlpn::Both => vec![LAFTO_HUB_ALPN.to_vec(), DUMBPIPE_ALPN.to_vec()],
                ListenAlpn::Lafto => vec![LAFTO_HUB_ALPN.to_vec()],
                ListenAlpn::Dumbpipe => vec![DUMBPIPE_ALPN.to_vec()],
            };
            let node = MeshNode::bind(secret, alpns).await?;
            if !node.wait_online().await {
                eprintln!(
                    "Warning: could not reach the home relay within 5s (ticket may be direct-only)"
                );
            }
            let ticket = node.ticket();
            eprintln!("Forwarding incoming Iroh streams to '{}'.", host);
            if json {
                eprintln!(
                    "{}",
                    serde_json::json!({"ticket": ticket.to_string(), "endpoint_id": node.id_hex(), "target": host})
                );
            } else {
                eprintln!("Endpoint id: {}", node.id_hex());
                eprintln!("To connect, use e.g.:");
                eprintln!("  lafto-iroh connect-tcp {ticket}");
                eprintln!("  dumbpipe connect-tcp --addr 127.0.0.1:7420 {ticket}");
            }
            let token = ctrl_c_token();
            serve_gateway(node.endpoint().clone(), &host, token).await?;
            node.close().await;
        }
        Command::Info { ticket } => {
            let t = connect_ticket(&ticket)?;
            println!("{}", format_ticket_info_json(&t)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn minted_hub_ticket() -> (iroh::SecretKey, iroh_tickets::endpoint::EndpointTicket) {
        let key = iroh::SecretKey::generate();
        let relay = iroh_base::RelayUrl::from_str("https://relay.example/").unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:4433".parse().unwrap();
        let ticket = iroh_tickets::endpoint::EndpointTicket::new(iroh_base::EndpointAddr::from_parts(
            key.public(),
            [
                iroh_base::TransportAddr::Relay(relay),
                iroh_base::TransportAddr::Ip(addr),
            ],
        ));
        (key, ticket)
    }

    #[test]
    fn diagnostics_summary_formats_direct_relay_and_unknown() {
        let direct = TransportDiagnostics {
            transport: TransportKind::Direct,
            is_direct: true,
            is_relay: false,
            rtt_ms: Some(12),
            remote_addr: Some("127.0.0.1:4433".into()),
            remote_id: Some("a".repeat(64)),
            reconnect_count: 0,
        };
        assert_eq!(
            format_diagnostics_summary(&direct),
            "transport=direct rtt=12ms remote=127.0.0.1:4433"
        );

        let relay = TransportDiagnostics {
            transport: TransportKind::Relay,
            is_direct: false,
            is_relay: true,
            rtt_ms: Some(48),
            remote_addr: Some("relay:https://relay.example/".into()),
            remote_id: Some("b".repeat(64)),
            reconnect_count: 2,
        };
        assert_eq!(
            format_diagnostics_summary(&relay),
            "transport=relay rtt=48ms remote=relay:https://relay.example/ reconnects=2"
        );

        let unknown = TransportDiagnostics::disconnected(None, 0);
        assert_eq!(
            format_diagnostics_summary(&unknown),
            "transport=unknown rtt=n/a remote=unknown"
        );
    }

    #[test]
    fn probe_report_human_and_json_surface_diagnostics_without_leaking_secrets() {
        let (key, ticket) = minted_hub_ticket();
        let raw_ticket = ticket.to_string();
        let secret_hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
        let public_hex = data_encoding::HEXLOWER.encode(key.public().as_bytes());

        let direct_diag = TransportDiagnostics {
            transport: TransportKind::Direct,
            is_direct: true,
            is_relay: false,
            rtt_ms: Some(7),
            remote_addr: Some("127.0.0.1:4433".into()),
            remote_id: Some(public_hex.clone()),
            reconnect_count: 0,
        };
        let report =
            ProbeReport::from_probe(&ticket, "/lafto/hub/1".into(), 19, direct_diag.clone());

        let human = format_probe_human(&report);
        assert!(human.contains(&redact(&raw_ticket)));
        assert!(human.contains("Transport  : direct (direct=true, relay=false)"));
        assert!(human.contains("RTT        : 7 ms"));
        assert!(human.contains("RemoteAddr : 127.0.0.1:4433"));
        assert!(human.contains("Connect    : 19 ms"));
        assert!(!human.contains(&raw_ticket), "must never leak raw ticket");
        assert!(!human.contains(&secret_hex), "must never leak secret key");

        let json_str = format_probe_json(&report).unwrap();
        assert!(!json_str.contains(&raw_ticket), "JSON must never leak raw ticket");
        assert!(!json_str.contains(&secret_hex), "JSON must never leak secret key");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["ticket"], redact(&raw_ticket));
        assert_eq!(parsed["alpn"], "/lafto/hub/1");
        assert_eq!(parsed["connect_ms"], 19);
        assert_eq!(parsed["transport"], "direct");
        assert_eq!(parsed["is_direct"], true);
        assert_eq!(parsed["is_relay"], false);
        assert_eq!(parsed["rtt_ms"], 7);
        assert_eq!(parsed["remote_addr"], "127.0.0.1:4433");
        assert_eq!(parsed["remote_id"], public_hex);
        assert_eq!(parsed["reconnect_count"], 0);

        // Relay report also renders clearly without secrets.
        let relay_diag = TransportDiagnostics {
            transport: TransportKind::Relay,
            is_direct: false,
            is_relay: true,
            rtt_ms: Some(63),
            remote_addr: Some("relay:https://relay.example/".into()),
            remote_id: Some(public_hex),
            reconnect_count: 1,
        };
        let relay_report =
            ProbeReport::from_probe(&ticket, "DUMBPIPEV0".into(), 85, relay_diag);
        let relay_human = format_probe_human(&relay_report);
        assert!(relay_human.contains("Transport  : relay (direct=false, relay=true)"));
        assert!(relay_human.contains("RTT        : 63 ms"));
        assert!(relay_human.contains("RemoteAddr : relay:https://relay.example/"));
        assert!(!relay_human.contains(&raw_ticket));
        assert!(!relay_human.contains(&secret_hex));
    }

    #[test]
    fn ticket_info_json_redacts_ticket_and_includes_addrs() {
        let (key, ticket) = minted_hub_ticket();
        let raw_ticket = ticket.to_string();
        let secret_hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
        let json_str = format_ticket_info_json(&ticket).unwrap();
        assert!(!json_str.contains(&raw_ticket));
        assert!(!json_str.contains(&secret_hex));
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["ticket"], redact(&raw_ticket));
        assert_eq!(
            parsed["endpoint_id"],
            data_encoding::HEXLOWER.encode(key.public().as_bytes())
        );
        assert_eq!(parsed["ip_addrs"], serde_json::json!(["127.0.0.1:4433"]));
        assert_eq!(
            parsed["relay_urls"],
            serde_json::json!(["https://relay.example/"])
        );
    }

    #[test]
    fn cli_parses_probe_and_aliases() {
        let args = Args::try_parse_from(["lafto-iroh", "probe", "@/tmp/hub.ticket"]).unwrap();
        match args.command {
            Command::Probe {
                ticket,
                mode,
                timeout,
                json,
            } => {
                assert_eq!(ticket, "@/tmp/hub.ticket");
                assert_eq!(mode, ModeArg::Lafto);
                assert_eq!(timeout, 15);
                assert!(!json);
            }
            other => panic!("expected Probe, got {other:?}"),
        }

        let args = Args::try_parse_from([
            "lafto-iroh",
            "diag",
            "endpointfixture",
            "--mode",
            "dumbpipe",
            "--timeout",
            "5",
            "--json",
        ])
        .unwrap();
        match args.command {
            Command::Probe {
                ticket,
                mode,
                timeout,
                json,
            } => {
                assert_eq!(ticket, "endpointfixture");
                assert_eq!(mode, ModeArg::Dumbpipe);
                assert_eq!(timeout, 5);
                assert!(json);
            }
            other => panic!("expected Probe via diag alias, got {other:?}"),
        }

        let args =
            Args::try_parse_from(["lafto-iroh", "diagnostics", "endpointfixture", "--json"])
                .unwrap();
        assert!(matches!(args.command, Command::Probe { json: true, .. }));
    }

    #[test]
    fn cli_parses_existing_subcommands_and_rejects_invalid_invocations() {
        let args = Args::try_parse_from([
            "lafto-iroh",
            "http",
            "@/tmp/hub.ticket",
            "GET",
            "/public/info",
            "--mode",
            "dumbpipe",
            "--timeout",
            "10",
        ])
        .unwrap();
        match args.command {
            Command::Http {
                ticket,
                mode,
                method,
                path,
                timeout,
                ..
            } => {
                assert_eq!(ticket, "@/tmp/hub.ticket");
                assert_eq!(mode, ModeArg::Dumbpipe);
                assert_eq!(method, "GET");
                assert_eq!(path, "/public/info");
                assert_eq!(timeout, 10);
            }
            other => panic!("expected Http, got {other:?}"),
        }

        let args = Args::try_parse_from([
            "lafto-iroh",
            "connect-tcp",
            "@/tmp/hub.ticket",
            "--addr",
            "127.0.0.1:17420",
        ])
        .unwrap();
        match args.command {
            Command::ConnectTcp { ticket, addr, mode } => {
                assert_eq!(ticket, "@/tmp/hub.ticket");
                assert_eq!(addr, "127.0.0.1:17420");
                assert_eq!(mode, ModeArg::Lafto);
            }
            other => panic!("expected ConnectTcp, got {other:?}"),
        }

        let args = Args::try_parse_from([
            "lafto-iroh",
            "listen-tcp",
            "--host",
            "127.0.0.1:7420",
            "--alpn",
            "lafto",
            "--json",
        ])
        .unwrap();
        match args.command {
            Command::ListenTcp {
                host, alpn, json, ..
            } => {
                assert_eq!(host, "127.0.0.1:7420");
                assert_eq!(alpn, ListenAlpn::Lafto);
                assert!(json);
            }
            other => panic!("expected ListenTcp, got {other:?}"),
        }

        let args = Args::try_parse_from(["lafto-iroh", "info", "@/tmp/hub.ticket"]).unwrap();
        assert!(matches!(args.command, Command::Info { .. }));

        assert!(Args::try_parse_from(["lafto-iroh", "probe"]).is_err());
        assert!(
            Args::try_parse_from(["lafto-iroh", "probe", "endpointfixture", "--mode", "bogus"])
                .is_err()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
    mod unix_ticket_file_tests {
        use super::*;
        use std::os::unix::fs::{symlink, PermissionsExt};

        fn fixture(dir: &std::path::Path, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }

        #[test]
        fn private_ticket_file_rejects_public_permissions_links_and_invalid_content() {
            let dir = tempfile::tempdir().unwrap();
            let private = fixture(dir.path(), "private", b"fixture-content\n", 0o600);
            assert_eq!(
                read_private_ticket(private.to_str().unwrap()).unwrap(),
                "fixture-content\n"
            );
            let public = fixture(dir.path(), "public", b"fixture-content", 0o644);
            assert!(read_private_ticket(public.to_str().unwrap()).is_err());
            let symlink_path = dir.path().join("symlink");
            symlink(&private, &symlink_path).unwrap();
            assert!(read_private_ticket(symlink_path.to_str().unwrap()).is_err());
            let hardlink = dir.path().join("hardlink");
            std::fs::hard_link(&private, &hardlink).unwrap();
            assert!(read_private_ticket(private.to_str().unwrap()).is_err());
            for (name, data) in [
                ("empty", Vec::new()),
                ("whitespace", b" \n\t".to_vec()),
                ("binary", vec![0xff]),
                ("large", vec![b'x'; 16385]),
            ] {
                let path = fixture(dir.path(), name, &data, 0o600);
                assert!(read_private_ticket(path.to_str().unwrap()).is_err());
            }
        }

        #[test]
        fn file_ticket_parses_without_echoing_rejected_contents() {
            let dir = tempfile::tempdir().unwrap();
            let key = iroh::SecretKey::generate();
            let ticket =
                iroh_mesh::ticket::loopback_ticket(key.public(), "127.0.0.1:1".parse().unwrap());
            let path = fixture(dir.path(), "valid", ticket.to_string().as_bytes(), 0o600);
            assert_eq!(
                connect_ticket(&format!("@{}", path.display())).unwrap(),
                ticket
            );
            let bad = fixture(dir.path(), "bad", b"fixture-private-value", 0o600);
            let error = connect_ticket(&format!("@{}", bad.display()))
                .unwrap_err()
                .to_string();
            assert_eq!(error, "invalid endpoint ticket (details withheld)");
            assert!(connect_ticket("@").is_err());
        }
    }
}
