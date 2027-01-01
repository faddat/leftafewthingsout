"""Python control layer for the existing Iroh/dumbpipe mesh.

Python owns orchestration and HTTP. The pinned `dumbpipe` executable owns QUIC,
NAT traversal, relay fallback, and endpoint identity; we do not reimplement QUIC.
"""

DUMBPIPE_ALPN = b"DUMBPIPEV0"
DUMBPIPE_HANDSHAKE = b"hello"
LAFTO_HUB_ALPN = b"/lafto/hub/1"
GATEWAY_ALPNS = (LAFTO_HUB_ALPN, DUMBPIPE_ALPN)

from .identity import default_secret_path, load_or_create_secret, secret_from_env_or_file
from .ticket import ParsedTicket, TicketError, classify, looks_like_ticket, parse_ticket, redact
from .node import MeshNode
from .http import IrohHttpClient, IrohHttpRequest, IrohHttpResponse, WireMode
from .tunnel import IrohProcess, serve_gateway, serve_tcp_tunnel

__all__ = [
    "DUMBPIPE_ALPN", "DUMBPIPE_HANDSHAKE", "LAFTO_HUB_ALPN", "GATEWAY_ALPNS",
    "default_secret_path", "load_or_create_secret", "secret_from_env_or_file",
    "ParsedTicket", "TicketError", "classify", "looks_like_ticket", "parse_ticket", "redact",
    "MeshNode", "IrohHttpClient", "IrohHttpRequest", "IrohHttpResponse", "WireMode",
    "IrohProcess", "serve_gateway", "serve_tcp_tunnel",
]
