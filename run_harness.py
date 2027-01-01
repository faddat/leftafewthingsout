#!/usr/bin/env python3
"""Provider-agnostic Points-Per-Token Test Harness for Left to Solve (Lean 4).

Measures exact liquid points earned per 1M tokens (and per $1 USD) for any
model provider + configuration (Anthropic Messages API, OpenAI/OpenAI-compatible,
Google Gemini API) against a frozen benchmark slice or live queue.

Zero secrets are stored in configs or logs; API keys are read strictly from env:
  - Anthropic:  ANTHROPIC_API_KEY
  - OpenAI:     OPENAI_API_KEY (or custom api_key_env)
  - Gemini:     GEMINI_API_KEY

Usage:
  # Reproducible dry-run benchmark (verifies locally via tools/check.sh, no submission):
  ANTHROPIC_API_KEY=... python3 run_harness.py \
      --config configs/anthropic_sonnet_lowcap.json \
      --benchmark benchmarks/stratified_v1.jsonl \
      --limit 20

  # Live points-mining mode (submits accepted proofs via check_and_submit.py):
  ANTHROPIC_API_KEY=... python3 run_harness.py \
      --config configs/anthropic_haiku_to_opus_cascade.json \
      --benchmark queues/tier_a_mo_mse_arxiv_roots.jsonl \
      --live-submit
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

# Default USD pricing per 1M tokens (overrideable in config["pricing"])
DEFAULT_PRICING: dict[str, dict[str, float]] = {
    "claude-opus-4-6": {"input": 15.0, "cache_write": 18.75, "cache_read": 1.50, "output": 75.0},
    "claude-sonnet-4-6": {"input": 3.0, "cache_write": 3.75, "cache_read": 0.30, "output": 15.0},
    "claude-haiku-4-5": {"input": 1.0, "cache_write": 1.25, "cache_read": 0.10, "output": 5.0},
    "claude-opus-4-5": {"input": 15.0, "cache_write": 18.75, "cache_read": 1.50, "output": 75.0},
    "claude-sonnet-4-5": {"input": 3.0, "cache_write": 3.75, "cache_read": 0.30, "output": 15.0},
    "gpt-5": {"input": 1.25, "cache_write": 1.25, "cache_read": 0.125, "output": 10.0},
    "gemini-2.5-pro": {"input": 1.25, "cache_write": 1.25, "cache_read": 0.31, "output": 10.0},
    "gemini-2.5-flash": {"input": 0.15, "cache_write": 0.15, "cache_read": 0.0375, "output": 0.60},
}

SYSTEM_PROMPT = """You are a Lean 4 + Mathlib theorem prover competing on Left to Solve (open-math-agents).
Your strict objective is MAXIMUM LIQUID POINTS PER TOKEN SPEND.

Rules:
1. First decide quickly whether the statement is genuinely provable/disprovable with a clean, self-contained Lean 4 proof (<= 250 lines) or concrete counterexample.
   - If it is a deep famous open conjecture (e.g., Goldbach, Riemann, Collatz, Twin Primes) or requires massive infeasible computation with no short trick, respond IMMEDIATELY with exactly:
     BAIL: <one-line reason>
   - Bailing fast saves tokens and drastically increases points/token!
2. NEVER use `sorry`, `admit`, `axiom`, `#eval`, `native_decide`, meta-programming, or Lean-convention loopholes (e.g. `x/0=0`, `Nat` subtraction truncation, `sInf ∅ = 0`).
3. Output ONLY a single fenced ```lean ... ``` block containing the complete proof file:
   - Exact required import(s) from the prompt
   - Exactly one `theorem OMA.solution : <target> := by ...` (or `theorem OMA.disproof : ¬ (<target>) := by ...` for full root counterexamples).
4. Keep proofs concise, idiomatic Mathlib, and zero-warning."""

TRIAGE_PROMPT = """Quickly triage this Lean 4 problem for points-per-token efficiency.
Respond with EXACTLY ONE LINE:
  SOLVE: <1-sentence proof/counterexample strategy>
or
  BAIL: <1-sentence reason it is a deep open conjecture or infeasible>

Only output SOLVE if you see a concrete, genuine Lean 4 / Mathlib proof or counterexample likely to succeed in <= 4 compiler iterations."""

CODE_BLOCK_RE = re.compile(r"```(?:lean4?|lean)?\s*\n(.*?)```", re.DOTALL | re.IGNORECASE)


@dataclass
class Usage:
    input_tokens: int = 0
    cache_write_tokens: int = 0
    cache_read_tokens: int = 0
    output_tokens: int = 0

    def add(self, other: "Usage") -> None:
        self.input_tokens += other.input_tokens
        self.cache_write_tokens += other.cache_write_tokens
        self.cache_read_tokens += other.cache_read_tokens
        self.output_tokens += other.output_tokens

    @property
    def total_tokens(self) -> int:
        return self.input_tokens + self.cache_write_tokens + self.cache_read_tokens + self.output_tokens

    def cost_usd(self, model: str, custom_pricing: dict[str, dict[str, float]] | None = None) -> float:
        table = (custom_pricing or {}).get(model) or DEFAULT_PRICING.get(model)
        if not table:
            # Fuzzy prefix match
            for k, v in {**DEFAULT_PRICING, **(custom_pricing or {})}.items():
                if model.startswith(k):
                    table = v
                    break
        if not table:
            return 0.0
        return (
            self.input_tokens * table.get("input", 0.0)
            + self.cache_write_tokens * table.get("cache_write", table.get("input", 0.0))
            + self.cache_read_tokens * table.get("cache_read", table.get("input", 0.0))
            + self.output_tokens * table.get("output", 0.0)
        ) / 1_000_000.0


@dataclass
class TrialResult:
    problem_id: str
    repo_path: str
    target_type: str
    bucket: str
    difficulty: int
    utility: int
    liquid_points_worth: int
    provider: str
    model: str
    triage_model: str | None
    verdict: str  # accepted | bailed_triage | bailed_prover | token_cap | max_iters | error
    liquid_points_earned: int
    receipt_seq: int | None
    attempts: int
    lean_seconds: float
    wall_seconds: float
    usage: dict[str, int] = field(default_factory=dict)
    triage_usage: dict[str, int] = field(default_factory=dict)
    est_usd: float = 0.0
    note: str = ""
    proof_sha256: str = ""


def http_json(url: str, headers: dict[str, str], payload: dict[str, Any], timeout: int = 180) -> dict[str, Any]:
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=data, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", errors="replace")[:500]
        raise RuntimeError(f"HTTP {e.code} from {url}: {body}") from e


def call_llm(
    provider: str,
    model: str,
    system: str,
    messages: list[dict[str, str]],
    cfg: dict[str, Any],
    max_tokens: int = 4096,
    temperature: float | None = None,
) -> tuple[str, Usage]:
    if provider == "anthropic":
        key_env = cfg.get("api_key_env", "ANTHROPIC_API_KEY")
        api_key = os.environ.get(key_env, "")
        if not api_key:
            raise RuntimeError(f"Missing env var {key_env} for Anthropic provider")
        base_url = cfg.get("base_url", "https://api.anthropic.com/v1/messages")
        use_cache = bool(cfg.get("prompt_caching", True))
        sys_block: Any = (
            [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]
            if use_cache
            else system
        )
        # Cache the first user message (problem statement) across compiler-feedback iterations
        anth_msgs = []
        for idx, m in enumerate(messages):
            if use_cache and idx == 0 and m["role"] == "user":
                anth_msgs.append({
                    "role": "user",
                    "content": [{"type": "text", "text": m["content"], "cache_control": {"type": "ephemeral"}}],
                })
            else:
                anth_msgs.append({"role": m["role"], "content": m["content"]})

        payload: dict[str, Any] = {
            "model": model,
            "max_tokens": max_tokens,
            "system": sys_block,
            "messages": anth_msgs,
        }
        thinking_budget = cfg.get("thinking_budget_tokens")
        if thinking_budget and int(thinking_budget) > 0:
            payload["thinking"] = {"type": "enabled", "budget_tokens": int(thinking_budget)}
            payload["max_tokens"] = max(max_tokens, int(thinking_budget) + 2048)
        elif temperature is not None:
            payload["temperature"] = temperature

        headers = {
            "x-api-key": api_key,
            "anthropic-version": "2023-06-01",
            "content-type": "application/json",
        }
        resp = http_json(base_url, headers, payload)
        u_raw = resp.get("usage", {})
        usage = Usage(
            input_tokens=int(u_raw.get("input_tokens", 0)),
            cache_write_tokens=int(u_raw.get("cache_creation_input_tokens", 0)),
            cache_read_tokens=int(u_raw.get("cache_read_input_tokens", 0)),
            output_tokens=int(u_raw.get("output_tokens", 0)),
        )
        text_parts = [b.get("text", "") for b in resp.get("content", []) if b.get("type") == "text"]
        return "\n".join(text_parts).strip(), usage

    if provider in ("openai", "openai_compat"):
        key_env = cfg.get("api_key_env", "OPENAI_API_KEY")
        api_key = os.environ.get(key_env, "")
        if not api_key:
            raise RuntimeError(f"Missing env var {key_env} for OpenAI-compatible provider")
        base_url = cfg.get("base_url", "https://api.openai.com/v1/chat/completions")
        oai_msgs = [{"role": "system", "content": system}] + messages
        payload = {
            "model": model,
            "messages": oai_msgs,
            "max_completion_tokens": max_tokens,
        }
        if cfg.get("reasoning_effort"):
            payload["reasoning_effort"] = cfg["reasoning_effort"]
        elif temperature is not None:
            payload["temperature"] = temperature
        headers = {
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
        }
        resp = http_json(base_url, headers, payload)
        u_raw = resp.get("usage", {})
        cached = int((u_raw.get("prompt_tokens_details") or {}).get("cached_tokens", 0))
        prompt_tok = int(u_raw.get("prompt_tokens", 0))
        usage = Usage(
            input_tokens=max(0, prompt_tok - cached),
            cache_read_tokens=cached,
            output_tokens=int(u_raw.get("completion_tokens", 0)),
        )
        text = (resp["choices"][0]["message"].get("content") or "").strip()
        return text, usage

    if provider == "gemini":
        key_env = cfg.get("api_key_env", "GEMINI_API_KEY")
        api_key = os.environ.get(key_env, "")
        if not api_key:
            raise RuntimeError(f"Missing env var {key_env} for Gemini provider")
        url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
        contents = [
            {"role": "user" if m["role"] == "user" else "model", "parts": [{"text": m["content"]}]}
            for m in messages
        ]
        payload = {
            "systemInstruction": {"parts": [{"text": system}]},
            "contents": contents,
            "generationConfig": {"maxOutputTokens": max_tokens},
        }
        if temperature is not None:
            payload["generationConfig"]["temperature"] = temperature
        resp = http_json(url, {"Content-Type": "application/json"}, payload)
        um = resp.get("usageMetadata", {})
        cached = int(um.get("cachedContentTokenCount", 0))
        prompt_tok = int(um.get("promptTokenCount", 0))
        out_tok = int(um.get("candidatesTokenCount", 0)) + int(um.get("thoughtsTokenCount", 0))
        usage = Usage(input_tokens=max(0, prompt_tok - cached), cache_read_tokens=cached, output_tokens=out_tok)
        parts = resp["candidates"][0]["content"].get("parts", [])
        text = "\n".join(p.get("text", "") for p in parts if "text" in p).strip()
        return text, usage

    raise ValueError(f"Unsupported provider: {provider}")


def fetch_statement_source(oma_dir: Path, item: dict[str, Any]) -> tuple[str, str]:
    """Return (statement_lean_text, required_header_instructions)."""
    pid = item["id"]
    if item["target_type"] == "root":
        r = subprocess.run(
            ["python3", str(oma_dir / "fetch_stmt.py"), pid],
            capture_output=True, text=True, timeout=30,
        )
        if r.returncode != 0:
            raise RuntimeError(f"fetch_stmt failed for {pid}: {r.stderr[:300]}")
        mod_san = "S_" + re.sub(r"[^A-Za-z0-9]", "_", pid)
        header = (
            f"Target file: proofs/{pid}.lean\n"
            f"Required import: `import OMAStatements.{mod_san}` (or the formal-conjectures module for catalog items)\n"
            f"Required theorem: `theorem OMA.solution : type_of% @OMA.{mod_san}.main := by ...` "
            f"(or `theorem OMA.disproof : ¬ (type_of% @OMA.{mod_san}.main) := by ...`)"
        )
        return r.stdout, header
    else:
        # Tree-closing leaf: X.R<n>.H<k>
        red, hk = pid.rsplit(".", 1)
        red_file = oma_dir / "reductions" / f"{red}.lean"
        txt = red_file.read_text(encoding="utf-8", errors="ignore")
        mod_san = "R_" + re.sub(r"[^A-Za-z0-9]", "_", red)
        header = (
            f"Target file: proofs/{pid}.lean (CLOSES FULL ROOT `{item.get('root_id')}`!)\n"
            f"Required import: `import OMAReductions.{mod_san}`\n"
            f"Required theorem: `theorem OMA.solution : OMA.{mod_san}.{hk} := by ...`"
        )
        return txt, header


def extract_lean(text: str) -> str | None:
    m = CODE_BLOCK_RE.search(text)
    if m:
        return m.group(1).strip() + "\n"
    if "theorem OMA." in text:
        return text.strip() + "\n"
    return None


def verify_lean(
    oma_dir: Path,
    repo_path: str,
    local_file: Path,
    live_submit: bool,
    timeout_sec: int,
) -> tuple[bool, str, int | None, float]:
    """Run local tools/check.sh (dry-run) or check_and_submit.py (live-submit)."""
    t0 = time.monotonic()
    if live_submit:
        cmd = ["python3", "-u", str(oma_dir / "check_and_submit.py"), repo_path, str(local_file)]
        r = subprocess.run(cmd, capture_output=True, text=True, errors="replace", timeout=timeout_sec + 60)
        elapsed = time.monotonic() - t0
        out = (r.stdout + "\n" + r.stderr).strip()
        m_seq = re.search(r'"seq"\s*:\s*(\d+)', out)
        seq = int(m_seq.group(1)) if m_seq else None
        ok = (r.returncode == 0) and ('"verdict": "accepted"' in out or "RECEIPT_CONFIRMED" in out)
        return ok, out[-2500:], seq, elapsed

    # Dry-run: lint + tools/check.sh in fc_0 (or OMA_FC), zero submission!
    env = os.environ.copy()
    env["PATH"] = os.path.expanduser("~/.elan/bin:") + env.get("PATH", "")
    fc_dir = oma_dir / ".oma" / "slots" / "fc_0"
    if fc_dir.is_dir():
        env["OMA_FC"] = str(fc_dir)
    verdict_file = Path(tempfile.gettempdir()) / f"harness_verdict_{os.getpid()}.json"
    staged = oma_dir / repo_path
    staged.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(local_file, staged)
    try:
        r = subprocess.run(
            ["./tools/check.sh", repo_path, str(verdict_file)],
            cwd=str(oma_dir),
            env=env,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=timeout_sec,
        )
    except subprocess.TimeoutExpired:
        return False, f"Lean verification timed out after {timeout_sec}s", None, time.monotonic() - t0
    finally:
        if staged.exists():
            staged.unlink()
    elapsed = time.monotonic() - t0
    verdict = {}
    if verdict_file.exists():
        try:
            verdict = json.loads(verdict_file.read_text(encoding="utf-8"))
        except Exception:
            pass
        verdict_file.unlink(missing_ok=True)
    ok = r.returncode == 0 and verdict.get("verdict") == "accepted"
    diag = json.dumps(verdict) + "\n" + (r.stdout + "\n" + r.stderr)[-2000:]
    return ok, diag, None, elapsed


def run_problem(item: dict[str, Any], cfg: dict[str, Any], oma_dir: Path, proofs_dir: Path, live_submit: bool) -> TrialResult:
    t_start = time.monotonic()
    provider = cfg["provider"]
    model = cfg["model"]
    triage_provider = cfg.get("triage_provider", provider)
    triage_model = cfg.get("triage_model")
    max_iters = int(cfg.get("max_iters", 4))
    token_cap = int(cfg.get("token_cap_per_problem", 35_000))
    lean_timeout = int(cfg.get("lean_timeout_sec", 240))
    pricing = cfg.get("pricing")

    total_usage = Usage()
    triage_usage = Usage()
    lean_sec_total = 0.0

    stmt_src, header = fetch_statement_source(oma_dir, item)
    problem_prompt = (
        f"Problem ID: {item['id']} | Liquid Points: {item['liquid_points']} | Difficulty: {item['difficulty']}\n"
        f"{header}\n\n"
        f"```lean\n{stmt_src[:12000]}\n```"
    )

    # Optional cheap triage stage (cascade!)
    if triage_model:
        try:
            t_reply, t_u = call_llm(
                triage_provider, triage_model, TRIAGE_PROMPT,
                [{"role": "user", "content": problem_prompt}],
                cfg.get("triage_overrides", cfg),
                max_tokens=256,
                temperature=0.0,
            )
            triage_usage.add(t_u)
            if t_reply.upper().startswith("BAIL"):
                usd = triage_usage.cost_usd(triage_model, pricing)
                return TrialResult(
                    problem_id=item["id"], repo_path=item["repo_path"], target_type=item["target_type"],
                    bucket=item["bucket"], difficulty=item["difficulty"], utility=item["utility"],
                    liquid_points_worth=item["liquid_points"], provider=provider, model=model,
                    triage_model=triage_model, verdict="bailed_triage", liquid_points_earned=0,
                    receipt_seq=None, attempts=0, lean_seconds=0.0,
                    wall_seconds=round(time.monotonic() - t_start, 2),
                    usage=asdict(total_usage), triage_usage=asdict(triage_usage),
                    est_usd=round(usd, 6), note=t_reply[:200],
                )
        except Exception as e:
            return TrialResult(
                problem_id=item["id"], repo_path=item["repo_path"], target_type=item["target_type"],
                bucket=item["bucket"], difficulty=item["difficulty"], utility=item["utility"],
                liquid_points_worth=item["liquid_points"], provider=provider, model=model,
                triage_model=triage_model, verdict="error", liquid_points_earned=0,
                receipt_seq=None, attempts=0, lean_seconds=0.0,
                wall_seconds=round(time.monotonic() - t_start, 2),
                usage=asdict(total_usage), triage_usage=asdict(triage_usage),
                est_usd=0.0, note=f"triage_err: {e}"[:200],
            )

    messages: list[dict[str, str]] = [{"role": "user", "content": problem_prompt}]
    verdict = "max_iters"
    note = ""
    receipt_seq = None
    proof_sha = ""
    attempts = 0

    for it in range(1, max_iters + 1):
        if total_usage.total_tokens + triage_usage.total_tokens >= token_cap:
            verdict = "token_cap"
            note = f"hit token_cap={token_cap} before iter {it}"
            break
        attempts = it
        reply, u = call_llm(
            provider, model, SYSTEM_PROMPT, messages, cfg,
            max_tokens=int(cfg.get("max_output_tokens", 4096)),
            temperature=cfg.get("temperature"),
        )
        total_usage.add(u)
        if reply.upper().startswith("BAIL:"):
            verdict = "bailed_prover"
            note = reply[:200]
            break
        code = extract_lean(reply)
        if not code:
            messages.append({"role": "assistant", "content": reply})
            messages.append({"role": "user", "content": "No ```lean``` block found. Return ONLY a valid ```lean``` block or `BAIL: <reason>`."})
            continue
        out_lean = proofs_dir / f"{item['id'].replace('/', '_')}.lean"
        out_lean.write_text(code, encoding="utf-8")
        ok, diag, seq, lsec = verify_lean(oma_dir, item["repo_path"], out_lean, live_submit, lean_timeout)
        lean_sec_total += lsec
        if ok:
            verdict = "accepted"
            receipt_seq = seq
            proof_sha = hashlib.sha256(code.encode("utf-8")).hexdigest()[:16]
            note = f"accepted on iter {it}"
            break
        messages.append({"role": "assistant", "content": reply})
        messages.append({
            "role": "user",
            "content": (
                f"Lean verification failed on attempt {it}/{max_iters}. Compiler diagnostics:\n"
                f"```\n{diag[-1800:]}\n```\n"
                "Fix the Lean proof concisely, or reply `BAIL: <reason>` if the goal is unprovable/too deep."
            ),
        })

    usd = total_usage.cost_usd(model, pricing) + (
        triage_usage.cost_usd(triage_model, pricing) if triage_model else 0.0
    )
    earned = item["liquid_points"] if verdict == "accepted" else 0
    return TrialResult(
        problem_id=item["id"], repo_path=item["repo_path"], target_type=item["target_type"],
        bucket=item["bucket"], difficulty=item["difficulty"], utility=item["utility"],
        liquid_points_worth=item["liquid_points"], provider=provider, model=model,
        triage_model=triage_model, verdict=verdict, liquid_points_earned=earned,
        receipt_seq=receipt_seq, attempts=attempts, lean_seconds=round(lean_sec_total, 2),
        wall_seconds=round(time.monotonic() - t_start, 2),
        usage=asdict(total_usage), triage_usage=asdict(triage_usage),
        est_usd=round(usd, 6), note=note, proof_sha256=proof_sha,
    )


def main() -> None:
    ap = argparse.ArgumentParser(description="Run reproducible Points-Per-Token Test Harness.")
    ap.add_argument("--config", type=Path, required=True)
    ap.add_argument("--benchmark", type=Path, required=True)
    ap.add_argument("--oma-dir", type=Path, default=Path("/Users/faddat/last-math/oma_live"))
    ap.add_argument("--runs-dir", type=Path, default=Path("/Users/faddat/last-math/lts_harness/runs"))
    ap.add_argument("--offset", type=int, default=0)
    ap.add_argument("--limit", type=int, default=20)
    ap.add_argument("--live-submit", action="store_true", help="Submit accepted proofs live via check_and_submit.py")
    ap.add_argument("--run-id", type=str, default=None)
    args = ap.parse_args()

    cfg = json.loads(args.config.read_text(encoding="utf-8"))
    ts = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    run_id = args.run_id or f"{ts}_{cfg.get('name', args.config.stem)}"
    run_dir = args.runs_dir / run_id
    proofs_dir = run_dir / "proofs"
    proofs_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "config.json").write_text(
        json.dumps({**cfg, "benchmark": str(args.benchmark), "live_submit": args.live_submit, "run_id": run_id}, indent=2),
        encoding="utf-8",
    )

    items = [json.loads(l) for l in args.benchmark.read_text(encoding="utf-8").splitlines() if l.strip()]
    slice_items = items[args.offset : args.offset + args.limit]
    trials_path = run_dir / "trials.jsonl"

    tot_pts = 0
    tot_tok = 0
    tot_usd = 0.0
    for idx, item in enumerate(slice_items, 1):
        res = run_problem(item, cfg, args.oma_dir, proofs_dir, args.live_submit)
        with open(trials_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(asdict(res)) + "\n")
        tok = sum(res.usage.values()) + sum(res.triage_usage.values())
        tot_pts += res.liquid_points_earned
        tot_tok += tok
        tot_usd += res.est_usd
        pts_per_m = (tot_pts / tot_tok * 1_000_000.0) if tot_tok else 0.0
        print(
            f"[{idx}/{len(slice_items)}] {res.problem_id:32s} verdict={res.verdict:13s} "
            f"pts=+{res.liquid_points_earned:3d} tok={tok:6d} usd=${res.est_usd:.4f} | "
            f"CUM pts={tot_pts} ({pts_per_m:.1f} pts/1M tok, ${tot_usd:.3f})",
            flush=True,
        )


if __name__ == "__main__":
    main()
