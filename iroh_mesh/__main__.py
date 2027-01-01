"""Small Python CLI for checking and opening the existing Iroh mesh tunnel."""

from __future__ import annotations

import argparse
import json
import time

from .http import IrohHttpClient, IrohHttpRequest, WireMode
from .node import MeshNode
from .ticket import parse_ticket, redact


def main() -> int:
    parser = argparse.ArgumentParser(prog="python -m iroh_mesh")
    sub = parser.add_subparsers(dest="command", required=True)
    health = sub.add_parser("health", help="query the hub through an existing loopback Iroh tunnel")
    health.add_argument("--endpoint", default="http://127.0.0.1:7420")
    connect = sub.add_parser("connect", help="open a loopback port tunneled to an Iroh endpoint")
    connect.add_argument("--ticket", required=True)
    connect.add_argument("--local-addr", default="127.0.0.1:17420")
    connect.add_argument("--secret-file")
    connect.add_argument("--alpn", help="optional custom ALPN, for example /lafto/hub/1")
    listen = sub.add_parser("listen", help="expose a loopback TCP service through an Iroh endpoint")
    listen.add_argument("--host", default="127.0.0.1:7420")
    listen.add_argument("--secret-file")
    listen.add_argument("--alpn", help="optional custom ALPN, for example /lafto/hub/1")
    listen.add_argument("--json", action="store_true", help="print the new endpoint ticket as JSON")
    request = sub.add_parser("request", help="send one HTTP request through a local Iroh tunnel")
    request.add_argument("--endpoint", default="http://127.0.0.1:7420")
    request.add_argument("--mode", choices=[x.value for x in WireMode], default=WireMode.DUMBPIPE.value)
    request.add_argument("--method", default="GET")
    request.add_argument("--path", default="/health")
    request.add_argument("--body", help="JSON request body")
    request.add_argument("--bearer")

    args = parser.parse_args()
    if args.command == "health":
        response = IrohHttpClient(args.endpoint).request(IrohHttpRequest.get("/health"))
        print(response.text())
        return 0 if response.is_ok else 2

    if args.command == "request":
        if args.body is None:
            req = IrohHttpRequest(args.method.upper(), args.path)
        else:
            req = IrohHttpRequest.json(args.method.upper(), args.path, json.loads(args.body))
        if args.bearer:
            req.bearer(args.bearer)
        response = IrohHttpClient(args.endpoint, WireMode(args.mode)).request(req)
        print(response.text())
        return 0 if response.is_ok else 2

    node = MeshNode.from_file(args.secret_file) if args.secret_file else MeshNode.from_environment()
    if args.command == "listen":
        ticket = node.generate_ticket()
        tunnel = node.listen_tcp(args.host, alpn=args.alpn)
        if args.json:
            print(json.dumps({"ticket": ticket, "endpoint_id": "managed by dumbpipe", "target": args.host}))
        else:
            print(f"Iroh listener is starting for {args.host}; ticket {redact(ticket)}", flush=True)
        print("Ctrl-C stops the listener.", flush=True)
    else:
        ticket = parse_ticket(args.ticket)
        tunnel = node.connect_tcp(ticket, args.local_addr, alpn=args.alpn)
        print(f"Iroh tunnel started: {tunnel.description}", flush=True)
        print("Ctrl-C stops the tunnel; the ticket is kept out of logs.", flush=True)
    try:
        while tunnel.running:
            time.sleep(1)
    except KeyboardInterrupt:
        pass
    finally:
        tunnel.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
