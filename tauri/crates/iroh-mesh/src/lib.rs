//! # iroh-mesh — leftafewthingsout Iroh QUIC mesh (native, for the Tauri app)
//!
//! Embeds the encrypted Iroh QUIC mesh that `join.bash` / `iroh_mesh.sh` reach through the
//! external `dumbpipe` binary. A Tauri app on Android/iOS/desktop cannot ship a Python
//! runtime or a separate `dumbpipe` executable, so the mesh is linked in natively here.
//! Everything is wire-compatible with the hub's existing `dumbpipe listen-tcp --host
//! 127.0.0.1:7420` deployment (dumbpipe v0.40.4, `iroh` 1.7 + `iroh-tickets` 1.0):
//!
//! * [`ticket`] — parse / validate / redact `endpoint…` tickets and reject legacy `node…`
//!   (iroh 0.x) tickets with a clear error instead of a confusing TLS failure.
//! * [`node`] — [`MeshNode`]: an Iroh [`Endpoint`] with a persistent Ed25519 identity
//!   (`IROH_SECRET` / `hub_iroh_secret.key`, the same 64-hex file the hub already writes).
//! * [`http`] — one HTTP/1.1 request per Iroh bidi stream (`hello` handshake + raw bytes,
//!   exactly what `dumbpipe connect-tcp` puts on the wire).
//! * [`tunnel`] — in-process `connect-tcp` / `listen-tcp` replacements.
//!
//! Security boundary (unchanged from the Python hub): nodes hold zero LLM API keys and zero
//! SSH submission keys; only the coordinator signs and submits. Tickets are routing info
//! (EndpointId + relay/IP addresses) but are treated as semi-secret and never logged in
//! full — use [`ticket::redact`].
//!
//! The Python hub (`iroh_cluster_hub.py`) speaks HTTP/1.0 and closes the connection after
//! each response, so one bidi stream per request is the natural mapping.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod http;
pub mod node;
pub mod ticket;
pub mod tunnel;

pub use http::{IrohHttpRequest, IrohHttpResponse, WireMode, REQUEST_ID_HEADER};
pub use node::{
    diagnostics_from_connection, load_or_create_secret, MeshNode, TransportDiagnostics,
    TransportKind,
};
pub use ticket::{parse_ticket, redact};
pub use tunnel::{ReconnectBackoff, TunnelDiagnosticsHandle};

/// ALPN and handshake of `dumbpipe` v0.40 (`n0-computer/dumbpipe`). The hub already exposes
/// `127.0.0.1:7420` under this ALPN, so connecting with it is what makes us compatible.
pub const DUMBPIPE_ALPN: &[u8] = b"DUMBPIPEV0";
/// The connecting side must write these 5 bytes first; the listening side strips them.
pub const DUMBPIPE_HANDSHAKE: [u8; 5] = *b"hello";

/// Our native hub ALPN: no handshake, multiple streams per QUIC connection, so the app can
/// pipeline `/heartbeat`, `/public/lease`, `/public/submit` over one connection.
pub const LAFTO_HUB_ALPN: &[u8] = b"/lafto/hub/1";
/// The ALPN list the gateway accepts.
pub const GATEWAY_ALPNS: [&[u8]; 2] = [LAFTO_HUB_ALPN, DUMBPIPE_ALPN];

pub type Result<T> = std::result::Result<T, MeshError>;

#[derive(Debug, thiserror::Error)]
pub enum MeshError {
    #[error(transparent)]
    Ticket(#[from] ticket::TicketError),
    #[error(transparent)]
    Http(#[from] http::HttpError),
    #[error(transparent)]
    Tunnel(#[from] tunnel::TunnelError),
    #[error("iroh endpoint bind failed: {0}")]
    Bind(#[from] iroh::endpoint::BindError),
    #[error("iroh connect failed: {0}")]
    Connect(#[from] iroh::endpoint::ConnectError),
    #[error("iroh handshake failed: {0}")]
    Connecting(#[from] iroh::endpoint::ConnectingError),
    #[error("iroh connection error: {0}")]
    Connection(#[from] iroh::endpoint::ConnectionError),
    #[error("writing to iroh stream failed: {0}")]
    Write(#[from] iroh::endpoint::WriteError),
    #[error("reading from iroh stream failed: {0}")]
    Read(#[from] iroh::endpoint::ReadError),
    #[error("reading iroh stream to end failed: {0}")]
    ReadToEnd(#[from] iroh::endpoint::ReadToEndError),
    #[error("reading exact bytes from iroh stream failed: {0}")]
    ReadExact(#[from] iroh::endpoint::ReadExactError),
    #[error("invalid secret key: {0}")]
    SecretKey(#[from] iroh::KeyParsingError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
