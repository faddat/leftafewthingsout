//! `lafto-iroh` — in-repo replacement for the `dumbpipe` binary used by `join.bash` /
//! `iroh_mesh.sh`, wire-compatible with the hub's existing deployment.
//!
//! ```text
//!   lafto-iroh ticket [--secret-file ~/.config/leftafewthingsout/hub_iroh_secret.key]
//!   lafto-iroh listen-tcp --host 127.0.0.1:7420            # gateway on the coordinator
//!   lafto-iroh connect-tcp <ticket> --addr 127.0.0.1:7420  # tunnel on a worker / desktop
//!   lafto-iroh http <ticket> GET /public/info              # one request over the mesh
//!   lafto-iroh info <ticket>                                # decode (redacted) a ticket
//! ```
//!
//! Identity: `IROH_SECRET` env var (64-hex or z32) or `--secret-file`; a missing file is
//! created with mode 0600 so the node's ticket stays stable across restarts.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use iroh_mesh::http::{http_request, IrohHttpRequest, WireMode};
use iroh_mesh::node::{load_or_create_secret, MeshNode};
use iroh_mesh::ticket::{parse_ticket, redact};
use iroh_mesh::tunnel::{serve_gateway, TcpTunnel, DEFAULT_HUB_TARGET, DEFAULT_TUNNEL_BIND};
use iroh_mesh::{DUMBPIPE_ALPN, LAFTO_HUB_ALPN};
use tokio_util::sync::CancellationToken;

#[derive(Parser, Debug)]
#[command(name = "lafto-iroh", version, about = "leftafewthingsout Iroh QUIC mesh (dumbpipe v0.40 compatible)")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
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

#[derive(ValueEnum, Clone, Copy, Debug)]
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
        #[arg(long, help = "File holding the 64-hex identity (created with 0600 if missing)")]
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
        /// `endpoint…` ticket of the hub gateway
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
    /// Local TCP listener → Iroh stream per connection (replaces `dumbpipe connect-tcp`)
    ConnectTcp {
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
    Info { ticket: String },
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .try_init();
    let args = Args::parse();
    match args.command {
        Command::Ticket { secret_file, no_wait, json } => {
            let secret = load_or_create_secret(secret_file.as_deref())?;
            let node = MeshNode::bind_gateway(secret).await?;
            if !no_wait && !node.wait_online().await {
                eprintln!("Warning: could not reach the home relay within 5s (ticket may be direct-only)");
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
                println!("ALPNs      : {} {}", String::from_utf8_lossy(LAFTO_HUB_ALPN), String::from_utf8_lossy(DUMBPIPE_ALPN));
            }
            node.close().await;
        }
        Command::Http { ticket, mode, method, path, body, bearer, timeout } => {
            let ticket = parse_ticket(&ticket)?;
            let secret = load_or_create_secret(None)?;
            let node = MeshNode::bind_client(secret).await?;
            let mut req = match body {
                Some(json) => IrohHttpRequest::json(method.to_uppercase(), path, &serde_json::from_str(&json)?),
                None => IrohHttpRequest::new(method.to_uppercase(), path),
            };
            if let Some(token) = bearer {
                req = req.bearer(&token);
            }
            let resp = http_request(node.endpoint(), &ticket, &req, mode.into(), Duration::from_secs(timeout)).await?;
            eprintln!("< {} {} ({} bytes, {} ms, alpn {})", resp.status, resp.reason, resp.body.len(), resp.elapsed_ms, resp.alpn);
            println!("{}", resp.text());
            node.close().await;
            if !resp.is_ok() {
                std::process::exit(2);
            }
        }
        Command::ConnectTcp { ticket, addr, mode } => {
            let ticket = parse_ticket(&ticket)?;
            let secret = load_or_create_secret(None)?;
            let node = MeshNode::bind_client(secret).await?;
            let tunnel = TcpTunnel::bind(node.endpoint().clone(), &ticket, &addr, mode.into()).await?;
            eprintln!(
                "lafto-iroh: tunneling {} -> hub {} over Iroh QUIC (Ctrl-C to stop)",
                tunnel.local_addr()?,
                redact(&ticket.to_string())
            );
            let token = ctrl_c_token();
            tunnel.serve(token).await?;
            node.close().await;
        }
        Command::ListenTcp { host, secret_file, alpn, json } => {
            let secret = load_or_create_secret(secret_file.as_deref())?;
            let alpns: Vec<Vec<u8>> = match alpn {
                ListenAlpn::Both => vec![LAFTO_HUB_ALPN.to_vec(), DUMBPIPE_ALPN.to_vec()],
                ListenAlpn::Lafto => vec![LAFTO_HUB_ALPN.to_vec()],
                ListenAlpn::Dumbpipe => vec![DUMBPIPE_ALPN.to_vec()],
            };
            let node = MeshNode::bind(secret, alpns).await?;
            if !node.wait_online().await {
                eprintln!("Warning: could not reach the home relay within 5s (ticket may be direct-only)");
            }
            let ticket = node.ticket();
            eprintln!("Forwarding incoming Iroh streams to '{}'.", host);
            if json {
                eprintln!("{}", serde_json::json!({"ticket": ticket.to_string(), "endpoint_id": node.id_hex(), "target": host}));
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
            let t = parse_ticket(&ticket)?;
            let addr = t.endpoint_addr();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ticket": redact(&t.to_string()),
                    "endpoint_id": data_encoding::HEXLOWER.encode(addr.id.as_bytes()),
                    "relay_urls": iroh_mesh::ticket::relay_urls(&t),
                    "ip_addrs": iroh_mesh::ticket::ip_addrs(&t).iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                }))?
            );
        }
    }
    Ok(())
}
