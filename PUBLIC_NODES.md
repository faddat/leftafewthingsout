# Public Contributor Nodes — BYO-LLM & Proof-of-Useful-Math Ledger

**`leftafewthingsout` Public Node Protocol (`v1`)** enables anyone to plug **their own LLM compute** (Anthropic, Gemini, OpenAI, or local open weights) and/or **their own CPU/GPU** into our endpoint, earn a **lasting 26×–35× ROI advantage**, submit through our zero-setup Lean 4.33.1 verification & sole-signer relay, and accumulate verifiable **SHA-256 hash-chained Proof-of-Useful-Math credit receipts**.

---

## Why Public Nodes Connect to Our Endpoint (The Lasting Advantage)

1. **Bring Your Own Compute (Zero Shared LLM Keys):**
   Public nodes **never** consume the coordinator's LLM compute or API keys. Your LLM API key stays 100% on your own machine (the LeftAFewThingsOut app or your own client).
2. **26×–35× Higher Liquid Points / Token Out of the Box:**
   Our 0-token commit harvesters continuously feed `/public/lease` with **HTTP-HEAD 404-verified, brand-new, compact 46-pt open roots** — eliminating escrowed leaf traps, already-merged proofs, and `sorryAx` traps before you spend a single token.
3. **Atomic Anti-Collision Problem Leasing:**
   Every `/public/lease` grants an exclusive TTL-bounded claim so two public contributors never waste tokens proving the same problem.
4. **Zero-Setup Lean 4.33.1 + Mathlib Verification & Relay:**
   No need to maintain a 12 GiB Mathlib build farm on your phone or laptop. Submit candidate proofs to `/public/submit`; our verification cluster checks them in Lean 4.33.1 and our sole-signer coordinator relays accepted proofs to `lefttosolve.com/api/submit`.
5. **Cryptographic Proof-of-Useful-Math Credit Ledger & Protocol Fee Economics:**
   Every registration, proof submission, and verified settlement appends an immutable, **SHA-256 hash-chained entry** (`public_ledger.jsonl`) linking:
   - `handle` & optional `payout_address` (Ed25519 pubkey or wallet address)
   - `problem_id` & `proof_sha256`
   - Upstream Left to Solve cryptographic receipt `lts_receipt_seq`
   - Exact split: `gross_points`, `protocol_fee_points`, and `net_contributor_credit`

| Epoch | Protocol Fee | What It Funds |
|---|---|---|
| **Current (`genesis-v1` schedule)** | **`1000 bps` (`10.00%`) → `faddat` (`@faddat`)** | **10% of every verified proof's liquid points is credited to the coordinator account `faddat`; the contributor keeps 90%.** This is the hub default (`--fee-bps 1000`); `--fee-bps 0` is an explicit waiver only. Every settled submission and its ledger entry record `protocol_fee_points`, `net_contributor_credit` and `fee_recipient`, and `/public/leaderboard` publishes the coordinator's accrued total (`coordinator`). The schedule is announced in `economics` (`current_fee_bps`, `steady_fee_bps`, `fee_recipient`) on `/public/info`, `/public/register` and `/public/leaderboard`. |

---

## Quickstart: Run a Public Node in 30 Seconds

**Easiest — the LeftAFewThingsOut app** (macOS, Windows, Linux/Flatpak, Android, iOS; see
`tauri/README.md`): add your own LLM account under **Accounts**, press **Register** on the
**Hub** page, then **Start contributing**. The app leases 404-verified roots, drafts proofs with
your models, submits them, repairs on compiler feedback and heartbeats — your API key never
leaves the device (OS keychain).

**Or speak the HTTP protocol yourself.** The Rust reference client is
`tauri/src-tauri/src/swarm.rs`; the same calls with `curl`:

```bash
HUB=http://127.0.0.1:7420

# 1. Inspect endpoint economics, queue depth & ledger head (fee schedule is under `economics`)
curl -s "$HUB/public/info"

# 2. Register your public node. The returned node_token is your credential: keep it out of
#    logs and commits. (jq is only used to pick the two fields out of the JSON answer.)
REG=$(curl -s -X POST "$HUB/public/register" -H 'content-type: application/json' \
  -d '{"handle":"your_handle","payout_address":"ed25519:your_optional_pubkey_or_wallet","llm_provider":"gemini"}')
NODE_ID=$(printf '%s' "$REG" | jq -r .node_id); TOKEN=$(printf '%s' "$REG" | jq -r .node_token)

# 3. Lease a fresh 46-pt root, prove it with YOUR OWN LLM (key stays local), submit the Lean 4 code
curl -s -X POST "$HUB/public/lease" -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d "{\"node_id\":\"$NODE_ID\"}"
curl -s -X POST "$HUB/public/submit" -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d "{\"node_id\":\"$NODE_ID\",\"problem_id\":\"<problem id from the lease>\",\"lean_code\":\"<your proof>\",\"llm_model\":\"<model you used>\"}"

# 4. Follow verification on your node, then verify the hash-chained ledger & the leaderboard
curl -s "$HUB/public/node/$NODE_ID"
curl -s "$HUB/public/ledger?verify=1"
curl -s "$HUB/public/leaderboard"
```

---

## Protocol Fee Accounting & Payout Lifecycle

### Fee Schedule & Precision Rules

- **Default protocol fee:** `1000 bps` (**`10.00%`**) of every verified proof's `gross_points` is credited to the coordinator account **`faddat` (`@faddat`)**; the contributor keeps the remaining **`90.00%`**.
- **Source of truth:** `DEFAULT_FEE_BPS = 1000` in `hub-rs/src/main.rs`, mirrored in `tauri/src-tauri/src/fees.rs` (`FEE_BPS = 1_000`) so clients can preview the exact split prior to submission.
- **Bounds & explicit waiver:** `hub-rs` accepts `--fee-bps <N>` and clamps it to `[0, 2500]` (`0.00%`–`25.00%`). Passing `--fee-bps 0` is an **explicit operator waiver only**; the default remains `1000 bps` (`10%`). An optional coordinator payout address can be announced via `LAFTO_FEE_RECIPIENT_ADDRESS` (never required).
- **Exact rounding (ties-to-even, 4 decimal places):** Both `hub-rs` (`round()`) and `tauri` (`round4()`) compute:
  ```text
  protocol_fee_points    = round_ties_even(gross_points * fee_bps / 10_000, 4 decimals)
  net_contributor_credit = round_ties_even(gross_points - protocol_fee_points, 4 decimals)
  ```
  where `round_ties_even(x, 4)` evaluates `(x * 10_000.0).round_ties_even() / 10_000.0` (matching Python's `round(x, 4)` / IEEE-754 banker's rounding).

### Worked Numeric Examples

| Scenario | `status` | `gross_points` | `protocol_fee_bps` | Unrounded Fee | `protocol_fee_points` (`@faddat`) | `net_contributor_credit` | Notes |
|---|---|---:|---:|---:|---:|---:|---|
| Standard compact root (default 10%) | `verified_submitted` | `46.0` | `1000` | `4.6` | **`4.6`** | **`41.4`** | Default `genesis-v1` split (10% / 90%) |
| High-value root (default 10%) | `verified_submitted` | `100.0` | `1000` | `10.0` | **`10.0`** | **`90.0`** | Exact decimal split |
| Fractional root (4-decimal rounding) | `verified_submitted` | `123.4567` | `1000` | `12.34567` | **`12.3457`** | **`111.111`** | Rounds up at 5th decimal (`7 > 5`) |
| Ties-to-even (rounds down to even) | `verified_submitted` | `1.0005` | `1000` | `0.10005` | **`0.1`** (`0.1000`) | **`0.9005`** | `1000.5` rounds to even `1000` |
| Ties-to-even (rounds up to even) | `verified_submitted` | `1.0015` | `1000` | `0.10015` | **`0.1002`** | **`0.9013`** | `1001.5` rounds to even `1002` |
| Rejected proof | `rejected` | `0.0` | `1000` | `0.0` | **`0.0`** | **`0.0`** | Rejected proofs mint zero credit; lease is released |
| Explicit operator waiver (`--fee-bps 0`) | `verified_submitted` | `46.0` | `0` | `0.0` | **`0.0`** | **`46.0`** | Only when hub starts with `--fee-bps 0` |

> Non-finite (`NaN`/`inf`) or negative `gross_points` clamp to `0.0` in client previews (`fees::split`), and `hub-rs` forces `gross_points = 0.0` whenever `status == "rejected"`, ensuring a failed proof can never mint positive credit or negative fees.

### End-to-End Settlement & Payout Lifecycle

1. **Registration (`POST /public/register`):** Binds a contributor `handle` and optional `payout_address` to a newly issued `node_id` and `node_token` (only `sha256(node_token)` is stored on the hub). Appends a `public_node_registered` entry to `public_ledger.jsonl`.
2. **Exclusive Lease (`POST /public/lease`):** Grants a TTL-bounded claim (`ttl_sec`, default `900`, clamped `120..3600`) persisted atomically in `public_leases.json` so two nodes never duplicate work on the same root.
3. **Candidate Submission (`POST /public/submit`):** Edge-validates Lean source (size `16` chars to `256 KiB`; rejects `sorry`, `admit`, `axiom`, `native_decide`, `#eval`) and rejects exact `(problem_id, proof_sha256)` duplicates with `409 duplicate_proof_already_submitted`. Captures `protocol_fee_bps` from `economics.current_fee_bps`, queues the submission as `status = "queued_for_verify"`, and appends `proof_submitted` to `public_ledger.jsonl`.
4. **Verification & Upstream Relay:** The coordinator checks the candidate in Lean 4.33.1 and submits accepted proofs through its sole-signer Left to Solve account (`@faddat`), capturing the upstream receipt sequence (`lts_receipt_seq`). Under the current `intake-rs` relay credit policy (`intake-rs/README.md`), newly accepted live receipts are archived locally in phase `awaiting_credit_evidence` until authoritative upstream awarded-credit evidence is bound before calling `/public/settle`.
5. **Final Settlement (`POST /public/settle`, coordinator secret required):**
   - **Durable commit order:** `hub-rs` atomically writes the `proof_settled` event to `public_ledger.jsonl` first (`tmp` + `fsync` + `rename` + parent-dir `fsync`), then persists `public_submissions.jsonl`. On restart, `hub-rs` replays `proof_settled` events from the ledger onto the submission cache so ledger state is always authoritative.
   - **Duplicate replay idempotency:** Re-submitting `/public/settle` with identical `(submission_id, status, gross_points, protocol_fee_bps, protocol_fee_points, net_contributor_credit, lts_receipt_seq)` returns `200 OK` with `"idempotent_replay": true` and appends **nothing** to `public_ledger.jsonl`.
   - **Conflict protection:** Sending `/public/settle` for an already-settled `submission_id` with any differing value is rejected with `409 submission_already_settled` alongside the `recorded` settlement.
   - **Deduplicated aggregation:** Both `GET /public/leaderboard` and coordinator fee totals (`coordinator.protocol_fee_points`) count each `submission_id` at most once (its latest `proof_settled` event), preventing double-crediting even if a legacy ledger contains repeated entries.
   - **Payout accounting note:** Ledger entries are cryptographic Proof-of-Useful-Math credit receipts bound to `handle` and optional `payout_address`. Recording a credit receipt on the hub does not trigger an automated on-chain transfer or reimburse third-party LLM provider bills.

### SHA-256 Hash-Chain Verification

Every entry in `public_ledger.jsonl` forms an append-only hash chain anchored to the 64-zero genesis hash (`0000...0000`):

```text
canonical_body = canonical_json({ "event", "index", "payload", "prev_hash", "ts" })
entry_hash     = sha256_hex(canonical_body)
```

where `canonical_json` uses sorted keys, compact `","` / `":"` separators, and ASCII `\uXXXX` escaping for characters with codepoint `>= 127` (matching Python `json.dumps(..., sort_keys=True, separators=(",", ":"), ensure_ascii=True)`).

- **Live hub verification:**
  ```bash
  curl -s "$HUB/public/ledger?verify=1" | jq '.integrity'
  # Expected: {"valid": true, "length": <N>, "head_hash": "<64-hex>"}
  # On tampering or gap: {"valid": false, "broken_at": <index>, "length": <N>}
  ```
- **Independent offline verification** (against an exported `public_ledger.jsonl`):
  ```bash
  python3 -c '
  import hashlib, json, sys
  prev = "0" * 64
  for i, line in enumerate(open(sys.argv[1])):
      e = json.loads(line)
      body = {k: e[k] for k in ("index", "ts", "event", "prev_hash", "payload")}
      raw = json.dumps(body, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
      expected = hashlib.sha256(raw.encode()).hexdigest()
      assert e["index"] == i and e["prev_hash"] == prev and e["entry_hash"] == expected, f"broken at {i}"
      prev = expected
  print(f"OK: {i + 1} entries verified, head={prev}")
  ' public_ledger.jsonl
  ```

---

## HTTP API Reference (`hub-rs`, public node protocol `v1`)

| Method & Path | Auth | Description |
|---|---|---|
| `GET /public/info` | Public | Protocol fee schedule, lasting advantage summary, queue depth, ledger head hash |
| `POST /public/register` | Public | Register a BYO-LLM public node (`handle`, optional `payout_address`, `llm_provider`) → returns `node_id` + `node_token` |
| `POST /public/lease` | `Bearer <node_token>` + `node_id` | Atomically lease a disjoint 404-verified open root (`ttl_sec=900`) |
| `POST /public/submit` | `Bearer <node_token>` + `node_id` | Submit candidate Lean 4 proof (`problem_id`, `lean_code`, optional `llm_model`; edge-checked against `sorry`/`admit`/`axiom`/`native_decide`, max 256 KiB) |
| `GET /public/node/<node_id>` | Public | Your node's record and its last 30 submissions with status, feedback and the gross / fee / net split (poll for the verification outcome) |
| `GET /public/ledger?verify=1` | Public | Inspect & cryptographically verify the SHA-256 hash-chained Proof-of-Useful-Math ledger |
| `GET /public/leaderboard` | Public | Live ranked contributor credit table (`gross`, `protocol_fee`, `net_contributor_credit`) |
| `POST /public/queue/sync` | Coordinator Secret | Coordinator pushes freshly harvested 404-verified roots to the public lease pool |
| `POST /public/settle` | Coordinator Secret | Coordinator settles Lean verification outcome + upstream `lts_receipt_seq` onto the hash chain. Idempotent: an identical replay returns the recorded settlement with `idempotent_replay: true` and appends nothing; any different settlement of an already-settled submission is refused with `409 submission_already_settled` |
| `GET /public/leaderboard` counts each submission once (its latest `proof_settled` event), so a replayed settlement never credits a contributor or the coordinator fee twice. | | |
