"""High-level node helpers built around the installed dumbpipe transport."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess

from .identity import default_secret_path, load_or_create_secret, secret_from_env_or_file
from .ticket import parse_ticket
from .tunnel import IrohProcess, serve_gateway, serve_tcp_tunnel


class MeshNode:
    """Persistent Iroh identity and tunnel factory.

    `dumbpipe` owns the actual Iroh endpoint. A Python object is intentionally a
    controller, not a second QUIC stack; this keeps the Mac and worker clients
    interoperable with the already-running hub.
    """

    def __init__(self, secret: str, *, binary: str | Path | None = None):
        self.secret = secret
        self.binary = str(binary) if binary is not None else (os.environ.get("DUMBPIPE_BIN") or "dumbpipe")

    @classmethod
    def from_file(cls, path: Path | None = None, *, binary: str | Path | None = None) -> "MeshNode":
        return cls(load_or_create_secret(path or default_secret_path()), binary=binary)

    @classmethod
    def from_environment(cls, *, env_var: str = "IROH_SECRET", path: Path | None = None, binary: str | Path | None = None) -> "MeshNode":
        secret = secret_from_env_or_file(env_var, path)
        return cls(secret or load_or_create_secret(None), binary=binary)

    def generate_ticket(self) -> str:
        executable = shutil.which(self.binary)
        if not executable:
            raise FileNotFoundError(f"dumbpipe executable not found: {self.binary}")
        env = os.environ.copy()
        env["IROH_SECRET"] = self.secret
        result = subprocess.run([executable, "generate-ticket"], env=env, check=True, capture_output=True, text=True)
        ticket = result.stdout.strip()
        return parse_ticket(ticket)

    def listen_tcp(self, host: str = "127.0.0.1:7420", *, alpn: str | None = None) -> IrohProcess:
        return serve_gateway(host, secret=self.secret, binary=self.binary, alpn=alpn)

    def connect_tcp(self, ticket: str, local_addr: str = "127.0.0.1:7420", *, alpn: str | None = None) -> IrohProcess:
        return serve_tcp_tunnel(ticket, local_addr, secret=self.secret, binary=self.binary, alpn=alpn)
