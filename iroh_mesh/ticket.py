"""Validate and redact Iroh endpoint tickets.

Ticket payload decoding and route selection stay with `dumbpipe`, which speaks
the same Iroh ticket format as the hub. This module performs the fast syntax gate.
"""

from __future__ import annotations

from dataclasses import dataclass
import re

MAX_TICKET_LEN = 1024
MIN_TICKET_LEN = 36
ENDPOINT_PREFIX = "endpoint"
LEGACY_NODE_PREFIX = "node"
_TICKET_RE = re.compile(r"^(?:endpoint|node)[a-z2-7]+$")


class TicketError(ValueError):
    pass


@dataclass(frozen=True)
class ParsedTicket:
    kind: str
    value: str


def looks_like_ticket(value: str) -> bool:
    text = value.strip()
    return MIN_TICKET_LEN <= len(text) <= MAX_TICKET_LEN and bool(_TICKET_RE.fullmatch(text))


def classify(value: str) -> ParsedTicket | None:
    text = value.strip()
    if not looks_like_ticket(text):
        return None
    return ParsedTicket("legacy_node" if text.startswith(LEGACY_NODE_PREFIX) else "endpoint", text)


def parse_ticket(value: str) -> str:
    text = value.strip()
    if not text:
        raise TicketError("ticket is empty")
    if len(text) > MAX_TICKET_LEN:
        raise TicketError(f"ticket length {len(text)} exceeds {MAX_TICKET_LEN}")
    if text.startswith(LEGACY_NODE_PREFIX):
        raise TicketError("legacy iroh 0.x node ticket; this mesh uses endpoint tickets from dumbpipe v0.40+")
    if len(text) < MIN_TICKET_LEN or not text.startswith(ENDPOINT_PREFIX) or not _TICKET_RE.fullmatch(text):
        raise TicketError("malformed ticket; expected lowercase base32 starting with 'endpoint'")
    return text


def redact(value: str) -> str:
    text = value.strip()
    if len(text) <= 24:
        return "endpoint…"
    return f"{text[:14]}…{text[-6:]}"
