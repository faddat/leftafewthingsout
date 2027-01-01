"""Python process controls for loopback-only Iroh tunnels.

The official dumbpipe binary handles QUIC and endpoint tickets. Python only
starts/stops it and never opens a public TCP listener itself.
"""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import shutil
import subprocess
from typing import Sequence

from .ticket import parse_ticket, redact


def _binary(value: str | Path | None = None) -> str:
    selected = str(value) if value is not None else (os.environ.get("DUMBPIPE_BIN") or "dumbpipe")
    resolved = shutil.which(selected)
    if not resolved:
        raise FileNotFoundError(f"dumbpipe executable not found: {selected}")
    return resolved


@dataclass
class IrohProcess:
    process: subprocess.Popen[bytes]
    description: str

    @property
    def running(self) -> bool:
        return self.process.poll() is None

    def close(self, timeout: float = 5.0) -> None:
        if self.process.poll() is not None:
            return
        self.process.terminate()
        try:
            self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=timeout)

    def wait(self) -> int:
        return self.process.wait()

    def __enter__(self) -> "IrohProcess":
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def _spawn(args: Sequence[str], *, binary: str | Path | None, secret: str | None, description: str) -> IrohProcess:
    env = os.environ.copy()
    if secret:
        env["IROH_SECRET"] = secret
    proc = subprocess.Popen(
        [_binary(binary), *args],
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    return IrohProcess(proc, description)


def serve_gateway(
    target: str = "127.0.0.1:7420",
    *,
    secret: str | None = None,
    binary: str | Path | None = None,
    alpn: str | None = None,
) -> IrohProcess:
    """Expose a local TCP service over an Iroh endpoint; target must stay loopback-only."""
    if not target.startswith(("127.0.0.1:", "[::1]:", "localhost:")):
        raise ValueError("Iroh gateway target must be a loopback TCP address")
    args = ["listen-tcp", "--host", target]
    if alpn:
        args.extend(["--custom-alpn", f"utf8:{alpn}"])
    return _spawn(args, binary=binary, secret=secret, description=f"Iroh listener -> {target}")


def serve_tcp_tunnel(
    ticket: str,
    local_addr: str = "127.0.0.1:7420",
    *,
    secret: str | None = None,
    binary: str | Path | None = None,
    alpn: str | None = None,
) -> IrohProcess:
    """Open a local TCP port that reaches the ticketed endpoint over Iroh QUIC."""
    endpoint_ticket = parse_ticket(ticket)
    if not local_addr.startswith(("127.0.0.1:", "[::1]:", "localhost:")):
        raise ValueError("Iroh tunnel local address must be loopback-only")
    args = ["connect-tcp", "--addr", local_addr]
    if alpn:
        args.extend(["--custom-alpn", f"utf8:{alpn}"])
    args.append(endpoint_ticket)
    return _spawn(args, binary=binary, secret=secret, description=f"Iroh tunnel -> {redact(endpoint_ticket)}")
