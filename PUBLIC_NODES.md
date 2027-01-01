# Public Contributor Nodes — BYO-LLM & Proof-of-Useful-Math Ledger

**`leftafewthingsout` Public Node Protocol (`v1`)** enables anyone to plug **their own LLM compute** (Anthropic, Gemini, OpenAI, or local open weights) and/or **their own CPU/GPU** into our endpoint, earn a **lasting 26×–35× ROI advantage**, submit through our zero-setup Lean 4.33.1 verification & sole-signer relay, and accumulate verifiable **SHA-256 hash-chained Proof-of-Useful-Math credit receipts**.

---

## Why Public Nodes Connect to Our Endpoint (The Lasting Advantage)

1. **Bring Your Own Compute (Zero Shared LLM Keys):**
   Public nodes **never** consume the coordinator's LLM compute or API keys. Your LLM API key stays 100% on your own machine (`public_node_client.py` or the iOS/Android app).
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
| **`genesis-v1` (Now)** | **`0 bps` (`0%`)** | Early contributors bootstrap the Proof-of-Useful-Math ledger at zero fee (upstream LTS credit appears under `@faddat` until split-credit/settlement goes live). |
| **Steady State (Planned)** | **`500 bps` (`5.00%`)** | Sustains the 0-token sniping pipeline, Lean 4.33.1 verification fleet, anti-collision router, and Proof-of-Useful-Math settlement rails. |

---

## Quickstart: Run a Public Node in 30 Seconds

```bash
# 1. Export YOUR OWN LLM API key locally (never transmitted to our endpoint!)
export GEMINI_API_KEY="..."     # or ANTHROPIC_API_KEY / OPENAI_API_KEY

# 2. Inspect endpoint economics, queue depth & ledger head
python3 public_node_client.py --endpoint http://127.0.0.1:7420 --info

# 3. Register your public node, lease a fresh 46-pt root, prove with YOUR LLM, and submit via us
python3 public_node_client.py \
  --endpoint http://127.0.0.1:7420 \
  --handle your_handle \
  --payout "ed25519:your_optional_pubkey_or_wallet" \
  --provider gemini \
  --rounds 5

# 4. Verify the hash-chained Proof-of-Useful-Math ledger & leaderboard
curl -s "http://127.0.0.1:7420/public/ledger?verify=1"
python3 public_node_client.py --endpoint http://127.0.0.1:7420 --leaderboard
```

---

## HTTP API Reference (`iroh_cluster_hub.py v3.0`)

| Method & Path | Auth | Description |
|---|---|---|
| `GET /public/info` | Public | Protocol fee schedule, lasting advantage summary, queue depth, ledger head hash |
| `POST /public/register` | Public | Register a BYO-LLM public node (`handle`, optional `payout_address`, `llm_provider`) → returns `node_id` + `node_token` |
| `POST /public/lease` | `Bearer <node_token>` | Atomically lease a disjoint 404-verified open root (`ttl_sec=900`) |
| `POST /public/submit` | `Bearer <node_token>` | Submit candidate Lean 4 proof (edge-checked against `sorry`/`admit`/`axiom`/`native_decide`, max 256 KiB) |
| `GET /public/ledger?verify=1` | Public | Inspect & cryptographically verify the SHA-256 hash-chained Proof-of-Useful-Math ledger |
| `GET /public/leaderboard` | Public | Live ranked contributor credit table (`gross`, `protocol_fee`, `net_contributor_credit`) |
| `POST /public/queue/sync` | Coordinator Secret | Coordinator pushes freshly harvested 404-verified roots to the public lease pool |
| `POST /public/settle` | Coordinator Secret | Coordinator settles Lean verification outcome + upstream `lts_receipt_seq` onto the hash chain |
