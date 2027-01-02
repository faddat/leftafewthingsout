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
