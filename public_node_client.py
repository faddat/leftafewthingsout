#!/usr/bin/env python3
"""
leftafewthingsout — Public Contributor Node Client (BYO-LLM)
=============================================================
Run a PUBLIC contributor node using YOUR OWN LLM API key (Anthropic, Gemini,
or OpenAI-compatible) while connecting to our endpoint to gain our lasting
advantage:
  1. Atomic leases of pre-screened, HTTP-HEAD 404-verified 46-pt compact open roots
     (26x-35x higher liquid points per 1M tokens, zero duplicate collisions).
  2. Zero-setup Lean 4.33.1 + Mathlib remote verification & sole-signer submission relay.
  3. SHA-256 hash-chained Proof-of-Useful-Math credit receipts bound to your handle
     and optional payout pubkey/wallet address (0% Genesis fee -> 5% steady-state fee).

Your LLM API key stays 100% on YOUR machine and is NEVER sent to our endpoint.
"""
import argparse
import json
import os
import pathlib
import sys
import time
import urllib.error
import urllib.request

CONFIG_PATH = pathlib.Path.home() / ".config/leftafewthingsout/public_node.json"


def http_json(url: str, method: str = "GET", payload=None, headers=None, timeout: int = 45):
    hdrs = {"Content-Type": "application/json", "User-Agent": "leftafewthingsout-public-node/1.0"}
    if headers:
        hdrs.update(headers)
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, {"error": raw}
    except urllib.error.URLError as e:
        raise RuntimeError(
            f"Cannot reach hub endpoint {url} ({e.reason}). "
            f"If connecting over Iroh, pass --ticket <IROH_HUB_TICKET> to join.bash so the encrypted tunnel opens on 127.0.0.1:7420 first."
        ) from None


def fetch_text(url: str, timeout: int = 30) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": "leftafewthingsout-public-node/1.0"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read().decode("utf-8", errors="replace")


def call_byo_llm(provider: str, model: str, statement_lean: str, problem_id: str, feedback: str = "") -> str:
    """Call the contributor's OWN LLM directly from their machine (keys NEVER leave client)."""
    prompt = (
        f"You are proving a Lean 4.33.1 + Mathlib theorem for Left to Solve (`{problem_id}`).\n"
        f"Return ONLY a valid complete Lean 4 proof file in a ```lean ... ``` block with ZERO `sorry`, `admit`, `axiom`, or `native_decide`.\n"
        f"Preserve the exact theorem name, namespace, and type signature.\n\n"
        f"Statement file:\n```lean\n{statement_lean}\n```\n"
    )
    if feedback:
        prompt += f"\nPrevious Lean compiler feedback to fix:\n{feedback}\n"

    if provider == "gemini":
        key = os.environ.get("GEMINI_API_KEY", "").strip()
        if not key:
            raise RuntimeError("Set GEMINI_API_KEY in your local shell (never sent to hub).")
        m = model or "gemini-2.5-pro"
        url = f"https://generativelanguage.googleapis.com/v1beta/models/{m}:generateContent?key={key}"
        code, resp = http_json(url, "POST", {"contents": [{"parts": [{"text": prompt}]}]}, timeout=120)
        if code != 200:
            raise RuntimeError(f"Gemini API HTTP {code}: {resp}")
        text = resp["candidates"][0]["content"]["parts"][0]["text"]
    elif provider == "anthropic":
        key = os.environ.get("ANTHROPIC_API_KEY", "").strip()
        if not key:
            raise RuntimeError("Set ANTHROPIC_API_KEY in your local shell (never sent to hub).")
        m = model or "claude-sonnet-4-5"
        code, resp = http_json(
            "https://api.anthropic.com/v1/messages",
            "POST",
            {"model": m, "max_tokens": 4096, "messages": [{"role": "user", "content": prompt}]},
            headers={"x-api-key": key, "anthropic-version": "2023-06-01"},
            timeout=120,
        )
        if code != 200:
            raise RuntimeError(f"Anthropic API HTTP {code}: {resp}")
        text = "".join(b.get("text", "") for b in resp.get("content", []) if b.get("type") == "text")
    elif provider == "openai":
        key = os.environ.get("OPENAI_API_KEY", "").strip()
        base = os.environ.get("OPENAI_BASE_URL", "https://api.openai.com/v1").rstrip("/")
        if not key:
            raise RuntimeError("Set OPENAI_API_KEY in your local shell (never sent to hub).")
        m = model or "gpt-4.1"
        code, resp = http_json(
            f"{base}/chat/completions",
            "POST",
            {"model": m, "messages": [{"role": "user", "content": prompt}]},
            headers={"Authorization": f"Bearer {key}"},
            timeout=120,
        )
        if code != 200:
            raise RuntimeError(f"OpenAI API HTTP {code}: {resp}")
        text = resp["choices"][0]["message"]["content"]
    else:
        raise RuntimeError(f"Unsupported provider: {provider}")

    if "```lean" in text:
        return text.split("```lean", 1)[1].split("```", 1)[0].strip() + "\n"
    if "```" in text:
        return text.split("```", 1)[1].split("```", 1)[0].strip() + "\n"
    return text.strip() + "\n"


def load_or_register(endpoint: str, handle: str, payout: str, provider: str):
    if CONFIG_PATH.exists():
        cfg = json.loads(CONFIG_PATH.read_text())
        if cfg.get("endpoint") == endpoint and cfg.get("handle") == handle and cfg.get("node_token"):
            return cfg
    code, resp = http_json(
        f"{endpoint}/public/register",
        "POST",
        {
            "handle": handle,
            "payout_address": payout,
            "llm_provider": f"byo-{provider}",
            "capabilities": ["byo-llm", "lean4-proof"],
        },
    )
    if code != 200 or not resp.get("ok"):
        raise RuntimeError(f"Registration failed (HTTP {code}): {resp}")
    cfg = {
        "endpoint": endpoint,
        "handle": handle,
        "payout_address": payout,
        "node_id": resp["node_id"],
        "node_token": resp["node_token"],
    }
    CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
    CONFIG_PATH.write_text(json.dumps(cfg, indent=2))
    try:
        os.chmod(CONFIG_PATH, 0o600)
    except Exception:
        pass
    print(f"[REGISTERED] node_id={cfg['node_id']} handle={handle} ledger_idx={resp.get('ledger_index')}")
    print(f"[ECONOMICS]  fee_bps={resp['economics']['current_fee_bps']} (planned steady={resp['economics']['planned_steady_fee_bps']} bps)")
    return cfg


def main():
    ap = argparse.ArgumentParser(description="Run a Public BYO-LLM Contributor Node on leftafewthingsout")
    ap.add_argument("--endpoint", default="http://127.0.0.1:7420", help="Hub HTTP endpoint (or local Iroh dumbpipe tunnel)")
    ap.add_argument("--handle", help="Your contributor handle (e.g. GitHub username)")
    ap.add_argument("--payout", default="", help="Optional payout pubkey / wallet address for Proof-of-Useful-Math ledger")
    ap.add_argument("--provider", choices=["gemini", "anthropic", "openai"], default="gemini")
    ap.add_argument("--model", default="", help="Optional model override for your BYO LLM")
    ap.add_argument("--rounds", type=int, default=1, help="Number of problems to lease and attempt")
    ap.add_argument("--info", action="store_true", help="Print endpoint protocol info & fee schedule")
    ap.add_argument("--leaderboard", action="store_true", help="Print live Proof-of-Useful-Math leaderboard")
    args = ap.parse_args()

    endpoint = args.endpoint.rstrip("/")
    if args.info:
        _, info = http_json(f"{endpoint}/public/info")
        print(json.dumps(info, indent=2))
        return
    if args.leaderboard:
        _, lb = http_json(f"{endpoint}/public/leaderboard")
        print(json.dumps(lb, indent=2))
        return

    if not args.handle:
        print("Error: --handle is required to register and contribute.", file=sys.stderr)
        sys.exit(2)

    cfg = load_or_register(endpoint, args.handle, args.payout, args.provider)
    auth_hdr = {"Authorization": f"Bearer {cfg['node_token']}"}

    for r in range(args.rounds):
        code, lease = http_json(
            f"{endpoint}/public/lease",
            "POST",
            {"node_id": cfg["node_id"], "ttl_sec": 900},
            headers=auth_hdr,
        )
        if code != 200 or not lease.get("ok"):
            print(f"[ROUND {r+1}] No problem leased: {lease}")
            break
        prob = lease["problem"]
        pid = prob["id"]
        print(f"\n[ROUND {r+1}] Leased {pid} ({prob.get('liquid_points', 46)} liquid pts, {prob.get('code_lines', '?')} lines)")
        stmt = fetch_text(lease["statement_raw_url"])
        print(f"[BYO-LLM] Calling your local {args.provider} key ({args.model or 'default'})...")
        lean_code = call_byo_llm(args.provider, args.model, stmt, pid)
        code, sub = http_json(
            f"{endpoint}/public/submit",
            "POST",
            {
                "node_id": cfg["node_id"],
                "problem_id": pid,
                "lean_code": lean_code,
                "llm_model": f"{args.provider}:{args.model or 'default'}",
            },
            headers=auth_hdr,
        )
        print(f"[SUBMITTED] HTTP {code}: {json.dumps(sub)}")
        time.sleep(1)


if __name__ == "__main__":
    main()
