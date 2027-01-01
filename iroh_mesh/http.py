"""HTTP client for a local dumbpipe tunnel to an Iroh hub."""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum
import json
import time
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

MAX_REQUEST_BYTES = 2 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024


class WireMode(str, Enum):
    DUMBPIPE = "dumbpipe"
    LAFTO = "lafto"

    @property
    def alpn(self) -> bytes:
        return b"DUMBPIPEV0" if self is WireMode.DUMBPIPE else b"/lafto/hub/1"

    @property
    def handshake(self) -> bool:
        return self is WireMode.DUMBPIPE


@dataclass
class IrohHttpRequest:
    method: str
    target: str
    headers: list[tuple[str, str]] = field(default_factory=list)
    body: bytes = b""

    @classmethod
    def get(cls, target: str) -> "IrohHttpRequest":
        return cls("GET", target)

    @classmethod
    def json(cls, method: str, target: str, value: Any) -> "IrohHttpRequest":
        return cls(method, target, [("content-type", "application/json")], json.dumps(value).encode())

    def header(self, name: str, value: str) -> "IrohHttpRequest":
        self.headers.append((name, value))
        return self

    def bearer(self, token: str) -> "IrohHttpRequest":
        return self.header("authorization", f"Bearer {token}")

    def validate(self) -> None:
        if not self.method or any(c not in "ABCDEFGHIJKLMNOPQRSTUVWXYZ-_" for c in self.method):
            raise ValueError("HTTP method must contain uppercase ASCII letters, '-' or '_'")
        if not self.target.startswith("/") or any(c in self.target for c in " \r\n"):
            raise ValueError("request target must be a path beginning with '/' and contain no spaces/newlines")
        if len(self.body) > MAX_REQUEST_BYTES:
            raise ValueError(f"request body exceeds {MAX_REQUEST_BYTES} bytes")
        for name, value in self.headers:
            if any(c in name + value for c in "\r\n\0"):
                raise ValueError("HTTP header contains a forbidden control character")


@dataclass(frozen=True)
class IrohHttpResponse:
    status: int
    reason: str
    headers: tuple[tuple[str, str], ...]
    body: bytes
    alpn: str
    elapsed_ms: int

    @property
    def is_ok(self) -> bool:
        return 200 <= self.status < 300

    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def json(self) -> Any:
        return json.loads(self.body)

    def header(self, name: str) -> str | None:
        return next((v for k, v in self.headers if k.lower() == name.lower()), None)


class IrohHttpClient:
    """Talk HTTP to a local port already connected by `dumbpipe connect-tcp`."""

    def __init__(self, endpoint: str = "http://127.0.0.1:7420", mode: WireMode = WireMode.DUMBPIPE):
        self.endpoint = endpoint.rstrip("/")
        self.mode = mode

    def request(self, request: IrohHttpRequest, timeout: float = 10.0) -> IrohHttpResponse:
        request.validate()
        headers = dict(request.headers)
        headers.setdefault("connection", "close")
        started = time.monotonic()
        req = Request(self.endpoint + request.target, data=request.body or None, headers=headers, method=request.method)
        try:
            with urlopen(req, timeout=timeout) as response:
                body = response.read(MAX_RESPONSE_BYTES + 1)
                status, reason, raw_headers = response.status, response.reason, response.headers
        except HTTPError as response:
            body = response.read(MAX_RESPONSE_BYTES + 1)
            status, reason, raw_headers = response.code, response.reason, response.headers
        except (URLError, TimeoutError) as exc:
            raise ConnectionError(f"Iroh loopback tunnel is unavailable at {self.endpoint}: {exc}") from exc
        if len(body) > MAX_RESPONSE_BYTES:
            raise ValueError(f"response exceeds {MAX_RESPONSE_BYTES} bytes")
        return IrohHttpResponse(
            int(status), str(reason), tuple((str(k), str(v)) for k, v in raw_headers.items()),
            body, self.mode.alpn.decode(), int((time.monotonic() - started) * 1000),
        )
