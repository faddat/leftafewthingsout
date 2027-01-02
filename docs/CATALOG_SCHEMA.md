# Canonical Model Catalog Schema & Synchronization Guide

LeftAFewThingsOut maintains a single canonical LLM model catalog derived from the Artificial Analysis leaderboard and OpenRouter public model index, merged with Hugging Face Inference Router repositories for open-weight models, and materialized into per-route `prover-rs` harness configs under `configs/aa/`.

> **Scope note:** This document covers the **LLM model catalog** (`tauri/src/data/aaCatalog.json`, `tauri/src/data/hf_repos.json`, `configs/aa/*.json`). For the separate upstream **mathematical problem catalog** (`open-math-agents/data/catalog.json`, `extra.json`, `extra2.json`, `extra3.json.gz`) used by statement harvesters, see `intake-rs/src/catalog.rs::catalog` and [`intake-rs/README.md`](../intake-rs/README.md).

---

## 1. Canonical Artifacts & Roles

| Artifact | Producer | Consumers | Snapshot Scale |
|---|---|---|---|
| `prover-rs/data/aa_api_providers.json` | Hand-maintained provider registry | `build_aa_catalog` | Static provider metadata |
| `tauri/src/data/aaCatalog.json` | `prover-rs` binary `build_aa_catalog` | `tauri/src-tauri/src/catalog.rs`, `aa_hf_repos`, `aa_harness_configs`, `intake-rs` validator | 55 providers, 218 models |
| `tauri/src/data/hf_repos.json` | `tauri` binary `aa_hf_repos` | `tauri/src-tauri/src/catalog.rs`, `aa_harness_configs` | 155 open-weight `slug → org/repo` entries |
| `configs/aa/aa_<slug>__<provider>.json` | `tauri` binary `aa_harness_configs` | `prover-rs` (`lts-prover`), `intake-rs` parity check | 348 concrete route configs |

At compile time, `tauri/src-tauri/src/catalog.rs` embeds both `aaCatalog.json` and `hf_repos.json` via `include_str!` and merges every mapped open-weight model into a synthetic Hugging Face route (`providerId: "huggingface"`, `idSource: "aa-model-weights"`) plus `"Hugging Face"` in `apiProviders`. Both the Tauri UI/prover and `aa_harness_configs` read this merged catalog.

---

## 2. Schema Specification

### 2.1 `tauri/src/data/aaCatalog.json`

Top-level JSON object:

| Field | Type | Required | Description |
|---|---|---|---|
| `source` | `string` | Yes | Provenance label (e.g. `"Artificial Analysis LLM Leaderboard + OpenRouter public model index"`) |
| `leaderboardUrl` | `string` | Yes | Upstream leaderboard URL (`https://artificialanalysis.ai/leaderboards/models`) |
| `fetchedAt` | `string` (RFC 3339) | Yes | UTC timestamp of the snapshot |
| `providers` | `object` (`providerId → Provider`) | Yes | Map of provider IDs to wire/auth/endpoint definitions |
| `models` | `array<Model>` | Yes | Leaderboard model entries, uniquely keyed by `slug` |

#### `providers.<providerId>` Object

| Field | Type | Description |
|---|---|---|
| `kind` | `string` | `"static"` (fixed base URL), `"template"` (enterprise/custom base URL), or `"local"` |
| `name` | `string` | Human-readable display name (e.g. `"Claude (Anthropic)"`) |
| `aa_names` | `array<string>` | Matching creator/provider labels on Artificial Analysis |
| `wire` | `string` | Wire dialect: `"openai_compat"`, `"anthropic"`, or `"gemini"` |
| `baseUrl` | `string` | Default API base URL (optional for template/local providers; `baseUrlCn` / `baseUrlTemplate` when applicable) |
| `chatPath` | `string` (optional) | Custom path appended to `baseUrl` (defaults to `"/chat/completions"` for `openai_compat`) |
| `auth` | `string` | Header scheme (`"bearer"`, `"x-api-key"`, `"api-key"`, `"x-goog-api-key"`) |
| `envVar` | `string` | Environment variable name for the API key (e.g. `"ANTHROPIC_API_KEY"`, `"HF_TOKEN"`) |
| `consoleKeyUrl` | `string` | Provider API key console URL |
| `openrouterPrefix` | `string` (optional) | Prefix used to mirror OpenRouter IDs onto first-party model IDs |
| `idFormat` | `string` | Resolution strategy (`"mirror"`, `"openrouter-suffix"`, `"unknown"`, etc.) |
| `badge` | `string` | Short UI badge text |
| `extraHeaders` | `object` (optional) | Additional static HTTP headers required by the provider |
| `note` | `string` (optional) | Human-readable provider note |

#### `models[]` Entry

| Field | Type | Required / Constraints | Description |
|---|---|---|---|
| `slug` | `string` | **Required**, unique, `[A-Za-z0-9_.-]+`, not `.` / `..` | Canonical Artificial Analysis model slug (e.g. `"claude-opus-5-6"`) |
| `name` | `string` | **Required**, non-empty | Leaderboard display name |
| `creator` | `string` | **Required**, non-empty | Model creator/organization |
| `levels` | `array<string>` | Optional | Reasoning effort variants listed on the leaderboard |
| `isReasoning` | `boolean` | Optional | Whether the model is a reasoning model |
| `isOpenWeights` | `boolean` | Optional | If `true`, must have a Hugging Face route via `hf_repos.json` |
| `parametersB` | `number \| null` | Optional | Total parameter count in billions (if published) |
| `intelligenceIndex` | `number \| null` | Finite when non-null | Artificial Analysis Intelligence Index score |
| `price1mInputTokens` | `number \| null` | Finite, `>= 0` when non-null | Leaderboard estimated input price (USD / 1M tokens) |
| `price1mOutputTokens` | `number \| null` | Finite, `>= 0` when non-null | Leaderboard estimated output price (USD / 1M tokens) |
| `cacheHitPrice` | `number \| null` | Finite, `>= 0` when non-null | Leaderboard estimated prompt-cache read price (USD / 1M tokens) |
| `contextWindowTokens` | `number \| null` | Finite, `> 0` when non-null | Maximum context window in tokens |
| `timeToFirstAnswerToken` | `number \| null` | Optional | Latency metric (seconds) |
| `outputSpeed` | `number \| null` | Optional | Generation speed (tokens/sec) |
| `openrouterId` | `string \| null` | Optional | Matched OpenRouter model ID (e.g. `"anthropic/claude-opus-5.6"`) |
| `openrouterHfId` | `string \| null` | Optional | Hugging Face ID reported by OpenRouter, if any |
| `openrouterMatch` | `string \| null` | Optional | Match quality (`"exact"`, `"loose"`, etc.) |
| `apiProviders` | `array<string>` | Optional | Human-readable providers serving the model |
| `routes` | `array<Route>` | Optional (array) | Concrete and placeholder API routes for this model |

#### `models[].routes[]` Entry

| Field | Type | Constraints | Description |
|---|---|---|---|
| `providerId` | `string` | Non-empty; must exist in top-level `providers` | Target provider key |
| `apiModelId` | `string \| null` | Non-empty string for callable routes; `null` for placeholder/template routes | Exact model ID sent on the wire |
| `idSource` | `string` | E.g. `"openrouter-exact"`, `"openrouter-mirror"`, `"aa-model-weights"`, `"none"` | Provenance of `apiModelId` |
| `needsBaseUrl` | `boolean` (optional) | `true` for enterprise/template routes (e.g. Azure) | Signals UI to prompt for a deployment base URL |

---

### 2.2 `tauri/src/data/hf_repos.json`

A sorted JSON object mapping `aa_slug` → Hugging Face repository ID (`"<org>/<repo>"`):

```json
{
  "a-x-k2": "skt/A.X-K2",
  "deepseek-v4-pro": "deepseek-ai/DeepSeek-V4-Pro-0813",
  "gpt-oss-120b": "openai/gpt-oss-120b"
}
```

- Built by `aa_hf_repos` by scraping the `"Model weights"` Hugging Face link from `https://artificialanalysis.ai/models/<slug>` with strict regex charset validation (`[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*`).
- Entries whose slug no longer appears in `aaCatalog.json` are automatically pruned.
- `tauri/src-tauri/src/catalog.rs` merges every entry into `routes[]` with `providerId: "huggingface"` so open-weight models are callable through `https://router.huggingface.co/v1/chat/completions` (`HF_TOKEN`).

---

### 2.3 `configs/aa/aa_<slug_underscored>__<provider_id>.json`

One sorted-key JSON config per concrete `(providerId, apiModelId)` route in the merged catalog, named `aa_<slug with '-' replaced by '_'>__<provider_id>.json`.

#### Core `prover-rs` Runtime Fields

| Field | Type | Constraints | Description |
|---|---|---|---|
| `name` | `string` | Required, unique across `configs/aa/` | Config identifier (matches filename stem) |
| `provider` | `string` | Required: `"openai_compat"`, `"anthropic"`, or `"gemini"` | Wire adapter in `prover-rs` |
| `model` | `string` | Required, non-empty | Exact model ID sent to the API |
| `api_key_env` | `string` | Required, non-empty | Environment variable supplying the provider key (keys are never stored in configs) |
| `base_url` | `string` | Present on `openai_compat` / `anthropic` routes | Concrete endpoint URL |
| `max_iters` | `integer` | `> 0` (default `3`) | Max Lean compile/repair iterations per problem |
| `max_output_tokens` | `integer` | `> 0` (default `4096`) | Per-turn output token cap |
| `token_cap_per_problem` | `integer` | `> 0` (default `30000`) | Cumulative token budget per problem |
| `lean_timeout_sec` | `integer` | `> 0` (default `240`) | Per-attempt Lean verification timeout |
| `extra_headers` | `object` (optional) | Present on OpenRouter routes | Static headers (`HTTP-Referer`, `X-Title`) |
| `prompt_caching` | `boolean` (optional) | Present (`true`) on Anthropic routes | Enables Anthropic prompt caching |
| `notes` | `string` | Informational | Route provenance summary |

#### Provenance & Pricing Fields (`aa_*` and `pricing`)

| Field | Type | Description |
|---|---|---|
| `aa_slug` | `string` | Must match a valid `slug` in `tauri/src/data/aaCatalog.json` |
| `aa_creator` | `string` | Copied from `model.creator` |
| `aa_intelligence_index` | `number` | Copied from `model.intelligenceIndex` (`0.0` if absent) |
| `aa_is_open_weights` | `boolean` | Copied from `model.isOpenWeights` |
| `aa_id_source` | `string` | Copied from `route.idSource` |
| `pricing` | `object` (optional) | **Must be keyed by `model`:** `{"<model>": {"input": <num>, "output": <num>, ["cache_read": <num>], ["cache_write": <num>]}}` in USD per 1M tokens. Omitted (never `0`) when price is unknown. |
| `aa_price_source` | `string` (optional) | Required whenever `pricing` is present; precedence order below |
| `aa_price_endpoint` | `string` (optional) | Required when `aa_price_source == "openrouter-endpoint"` (names the OpenRouter endpoint tag) |

#### Pricing Precedence (`aa_harness_configs`)

1. **`openrouter`** — For `openrouter` routes, OpenRouter's published `/api/v1/models` price for `model` (cheapest endpoint).
2. **`openrouter-endpoint`** — For non-OpenRouter providers also listed on OpenRouter's `/api/v1/models/{id}/endpoints`, the listed price of that provider's own non-`flex` endpoint; records `aa_price_endpoint`.
3. **`artificial-analysis`** — Fallback estimate from `aaCatalog.json` (`price1mInputTokens`, `price1mOutputTokens`, optional `cacheHitPrice`), only when `input > 0 || output > 0`.
4. **Omitted** — If no source has a positive/known price, `pricing` and `aa_price_*` are omitted so `prover-rs` reports the route as unpriced rather than falsely `$0`.

---

## 3. Synchronization Workflow

Run the pipeline in order whenever refreshing the Artificial Analysis leaderboard, OpenRouter index, or route pricing:

```sh
# 1. Refresh aaCatalog.json (from lts_harness/)
cargo run --manifest-path prover-rs/Cargo.toml --bin build_aa_catalog -- \
  --refresh \
  --output tauri/src/data/aaCatalog.json \
  --report tauri/AA_CATALOG.md

# 2. Refresh open-weight Hugging Face repo mappings (from lts_harness/tauri/)
cd tauri
cargo run -p leftafewthingsout-app --bin aa_hf_repos
cargo run -p leftafewthingsout-app --bin aa_hf_repos -- --check

# 3. Fetch per-provider OpenRouter endpoint prices (git-ignored cache under scripts/.cache/)
#    and generate/reprice configs/aa/*.json (add --dry-run to preview)
cargo run -p leftafewthingsout-app --bin aa_harness_configs -- --fetch-endpoints
cargo run -p leftafewthingsout-app --bin aa_harness_configs -- --reprice

# 4. Validate offline across all three layers
cargo run -p leftafewthingsout-app --bin aa_harness_configs -- --check
cargo test -p leftafewthingsout-app catalog
```

Then audit `prover-rs` pricing resolution from `lts_harness/prover-rs/`:

```sh
cargo run -p lts-prover -- pricing ../configs/aa
```

Note that `aa_harness_configs` **never** overwrites hand-tuned execution parameters (`max_iters`, `token_cap_per_problem`, etc.) in existing `configs/aa/*.json` files; `--reprice` updates only `pricing`, `aa_price_source`, and `aa_price_endpoint`.

---

## 4. Schema Validation & Drift Detection (`intake-rs` & `tauri`)

Three independent checks keep `aaCatalog.json`, `hf_repos.json`, and `configs/aa/` synchronized:

1. **`tauri/src-tauri/src/catalog.rs` unit tests (`cargo test -p leftafewthingsout-app catalog`):**
   - Verifies `aaCatalog.json` and `hf_repos.json` parse and merge cleanly.
   - Asserts every `isOpenWeights: true` model has a concrete `huggingface` route.
   - Asserts every route's `providerId` exists in `providers` and `apiModelId` is string or null.
2. **`aa_harness_configs --check`:**
   - Verifies every `configs/aa/*.json` file is valid JSON, every `pricing` object is keyed by its exact `model` ID (rejecting legacy flat `{input, output}` blocks), `input`/`output` are numeric, `aa_price_source` is valid, and `openrouter-endpoint` prices carry a non-empty `aa_price_endpoint`.
3. **`intake-rs/src/catalog.rs` schema & parity library:**
   - `validate_model_catalog(&Value) -> Result<ModelCatalogReport>`: enforces top-level object + `models` array + `providers` map, validates slug syntax and reports `duplicate_slugs`, checks required `name`/`creator`, finite `intelligenceIndex`, non-negative pricing, positive `contextWindowTokens`, and route `providerId`/`apiModelId` integrity.
   - `validate_aa_config_entry(&Path, &Value)`: validates required string fields (`name`, `aa_slug`, `provider`, `model`, `api_key_env`), valid `aa_slug`, and positive integer bounds on `max_iters`, `max_output_tokens`, `lean_timeout_sec`, and `token_cap_per_problem`.
   - `check_aa_catalog_parity(configs_aa_dir, aa_catalog_path)` and `check_repo_aa_parity(repo_root)`: cross-checks `configs/aa/*.json` against `tauri/src/data/aaCatalog.json` and emits a structured `ConfigCatalogParityReport` (`has_drift()`, `duplicate_config_names`, `orphan_config_slugs`, `missing_config_slugs`, `config_issues`, and nested `catalog_report`).
