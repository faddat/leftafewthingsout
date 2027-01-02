//! Writes `configs/aa/*.json` harness configs for every Artificial Analysis model route.
//!
//! Usage (from `lts_harness/tauri`):
//!   cargo run -p leftafewthingsout-app --bin aa_harness_configs                        # write missing configs
//!   cargo run -p leftafewthingsout-app --bin aa_harness_configs -- --fetch-endpoints    # cache OpenRouter's per-provider prices
//!   cargo run -p leftafewthingsout-app --bin aa_harness_configs -- --reprice            # refresh `pricing` of existing configs
//!   cargo run -p leftafewthingsout-app --bin aa_harness_configs -- --check              # exit 1 if prover-rs cannot read a price
//!   (add `--dry-run` to only print what would change)
//!
//! Config schema is the one `prover-rs` reads (`provider`, `model`, `api_key_env`, `base_url`,
//! `max_iters`, …) plus `aa_*` provenance fields. Existing configs are only ever touched by
//! `--reprice`, and only their `pricing` / `aa_price_*` keys.
//!
//! `pricing` is keyed by the model id the prover sends: `prover-rs` costs an attempt with
//! `pricing.<model>.{input,cache_write,cache_read,output}` in USD per 1M tokens. A flat
//! `{input, output, …}` block is silently ignored by older provers, which is what the first
//! version of this generator wrote. An unknown price is omitted, never `0`. Keys are written in
//! sorted order (`serde_json` without `preserve_order`).
//!
//! Where a price comes from (`aa_price_source`), best first:
//!   `openrouter-endpoint` — the listed price of the route's own provider for that model
//!                           (DeepInfra's price for a `deepinfra` route), from OpenRouter's
//!                           per-model endpoint listing; `aa_price_endpoint` names the tag.
//!   `openrouter`          — the OpenRouter route: OpenRouter's published model price (its
//!                           cheapest endpoint; a run may land on a dearer one).
//!   `artificial-analysis` — the model's price on the leaderboard: an estimate, not a route
//!                           price. A model listed at $0 is not a free route, so that stays
//!                           unknown.
//! Offline, only cached data is read. `--fetch-endpoints` downloads the per-model listings into
//! `scripts/.cache/openrouter_endpoints/` (git-ignored) and contacts nobody but `openrouter.ai`.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `build_aa_catalog` leaves the OpenRouter model index here (git-ignored, optional).
const OPENROUTER_CACHE: &str = "../scripts/.cache/openrouter_models.json";
/// This generator keeps `/api/v1/models/{id}/endpoints` answers here (git-ignored, optional).
const ENDPOINTS_CACHE: &str = "../scripts/.cache/openrouter_endpoints";
const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
const OPENROUTER_HOST: &str = "openrouter.ai";

/// Price sources, recorded as `aa_price_source` in every priced config.
const SOURCE_ENDPOINT: &str = "openrouter-endpoint";
const SOURCE_OPENROUTER: &str = "openrouter";
const SOURCE_AA: &str = "artificial-analysis";

/// A route's price: the block the prover reads and where it came from.
#[derive(Clone, Debug, PartialEq)]
struct Priced {
    /// `{"<model id>": {input, [cache_write], [cache_read], output}}`, USD per 1M tokens.
    block: Value,
    source: &'static str,
    /// OpenRouter endpoint tag when `source` is `openrouter-endpoint`.
    endpoint: Option<String>,
}

/// Catalog provider id -> OpenRouter `provider_name` spellings whose listed price is what that
/// provider's own API charges, best first. A provider missing here has no exact route price to
/// look up. (Spellings are those of the cached listings, 2027-01.)
fn provider_aliases(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        "anthropic" => &["Anthropic"],
        "openai" => &["OpenAI"],
        // The config talks to generativelanguage.googleapis.com (AI Studio); OpenRouter also
        // lists some models under plain "Google", which is the Vertex route.
        "google" => &["Google AI Studio", "Google"],
        "mistral" => &["Mistral"],
        "qwen" => &["Alibaba"],
        "deepseek" => &["DeepSeek"],
        "cohere" => &["Cohere"],
        "baidu" => &["Baidu"],
        "tencent" => &["Tencent"],
        "minimax" => &["Minimax"],
        "stepfun" => &["StepFun"],
        "upstage" => &["Upstage"],
        "zai" => &["Z.AI"],
        "kimi" => &["Moonshot AI"],
        "liquid" => &["Liquid"],
        "deepinfra" => &["DeepInfra"],
        "fireworks" => &["Fireworks"],
        "friendliai" => &["Friendli"],
        "nebius" => &["Nebius"],
        "novita" => &["Novita"],
        "siliconflow" => &["SiliconFlow"],
        "together" => &["Together"],
        _ => &[],
    }
}

/// Everything the generator prices from: cached files, plus what `--fetch-endpoints` downloads.
struct Prices {
    /// `/api/v1/models`: the published price of every OpenRouter model.
    openrouter: Option<Value>,
    /// `/api/v1/models/{id}/endpoints` per OpenRouter model id: each provider's own price.
    endpoints: BTreeMap<String, Value>,
}

impl Prices {
    fn openrouter_model(&self, model_id: &str) -> Option<&Value> {
        self.openrouter.as_ref()?["data"].as_array()?.iter().find(|m| m["id"].as_str() == Some(model_id))
    }

    /// The listed price of `provider_id`'s own endpoint for an OpenRouter model, with the
    /// endpoint's tag. The first matching alias wins (the route the config actually calls);
    /// among its endpoints the standard tag comes first (no `flex` scheduling or quantisation
    /// leg), then the cheapest.
    fn endpoint(&self, openrouter_id: &str, provider_id: &str) -> Option<(Map<String, Value>, String)> {
        let aliases = provider_aliases(provider_id);
        if aliases.is_empty() {
            return None;
        }
        let endpoints = self.endpoints.get(openrouter_id)?["endpoints"].as_array()?;
        // (alias rank, flex, tag depth, input price): false sorts before true, so standard
        // tags win over `flex` variants.
        type EndpointRank = (usize, bool, usize, f64);
        let mut best: Option<(EndpointRank, Map<String, Value>, String)> = None;
        for e in endpoints {
            let name = e["provider_name"].as_str().unwrap_or("");
            let Some(rank) = aliases.iter().position(|a| a.eq_ignore_ascii_case(name)) else { continue };
            let Some(block) = block_from_openrouter(&e["pricing"]) else { continue };
            let tag = e["tag"].as_str().unwrap_or("");
            let flex = tag.split('/').any(|leg| leg.eq_ignore_ascii_case("flex"));
            let candidate: EndpointRank = (rank, flex, tag.matches('/').count(), block["input"].as_f64().unwrap_or(0.0));
            if best.as_ref().is_none_or(|b| candidate < b.0) {
                best = Some((candidate, block, tag.to_owned()));
            }
        }
        best.map(|(_, block, tag)| (block, tag))
    }
}

fn wire_of(provider: &Value) -> &'static str {
    match provider["wire"].as_str() {
        Some("anthropic") => "anthropic",
        Some("gemini") => "gemini",
        _ => "openai_compat",
    }
}

/// Whole-dollar prices print as integers (`1`, not `1.0`).
fn num(v: f64) -> Value {
    if v.fract() == 0.0 { json!(v as u64) } else { json!(v) }
}

/// OpenRouter quotes USD per token as a string; the configs want USD per 1M tokens.
fn per_million(usd_per_token: &str) -> Option<f64> {
    let v: f64 = usd_per_token.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| ((v * 1e6) * 1e6).round() / 1e6)
}

/// `{input, [cache_write], [cache_read], output}` from an OpenRouter `pricing` object.
/// `None` unless both input and output are prices.
fn block_from_openrouter(p: &Value) -> Option<Map<String, Value>> {
    let (input, output) = (p["prompt"].as_str().and_then(per_million)?, p["completion"].as_str().and_then(per_million)?);
    let mut block = Map::new();
    block.insert("input".into(), num(input));
    if let Some(v) = p["input_cache_write"].as_str().and_then(per_million) {
        block.insert("cache_write".into(), num(v));
    }
    if let Some(v) = p["input_cache_read"].as_str().and_then(per_million) {
        block.insert("cache_read".into(), num(v));
    }
    block.insert("output".into(), num(output));
    Some(block)
}

fn keyed(model_id: &str, block: Map<String, Value>) -> Value {
    json!({ model_id: Value::Object(block) })
}

/// Price of one route, keyed by the model id the prover sends; `None` when no source knows it.
fn pricing_for(provider_id: &str, model_id: &str, model: &Value, prices: &Prices) -> Option<Priced> {
    // 1. The OpenRouter route itself: OpenRouter's published price for the model.
    if provider_id == "openrouter" {
        if let Some(block) = prices.openrouter_model(model_id).and_then(|m| block_from_openrouter(&m["pricing"])) {
            return Some(Priced { block: keyed(model_id, block), source: SOURCE_OPENROUTER, endpoint: None });
        }
    }
    // 2. Any other provider that also serves the model through OpenRouter: the listed price of
    //    that provider's own endpoint.
    if let Some(orid) = model["openrouterId"].as_str() {
        if let Some((block, tag)) = prices.endpoint(orid, provider_id) {
            return Some(Priced { block: keyed(model_id, block), source: SOURCE_ENDPOINT, endpoint: Some(tag) });
        }
    }
    // 3. The Artificial Analysis model price — an estimate. A model listed at $0 is not a free
    //    route, so that stays unknown.
    let (input, output) = (model["price1mInputTokens"].as_f64()?, model["price1mOutputTokens"].as_f64()?);
    if !(input > 0.0 || output > 0.0) {
        return None;
    }
    let mut block = Map::new();
    block.insert("input".into(), num(input));
    if let Some(v) = model["cacheHitPrice"].as_f64() {
        block.insert("cache_read".into(), num(v));
    }
    block.insert("output".into(), num(output));
    Some(Priced { block: keyed(model_id, block), source: SOURCE_AA, endpoint: None })
}

/// Set (or drop) `pricing` + `aa_price_*` on a config; `Ok(true)` when something changed.
fn apply_pricing(cfg: &mut Value, pricing: Option<Priced>) -> Result<bool, String> {
    const KEYS: [&str; 3] = ["pricing", "aa_price_source", "aa_price_endpoint"];
    let obj = cfg.as_object_mut().ok_or_else(|| "config is not a JSON object".to_owned())?;
    let before: Vec<Option<Value>> = KEYS.iter().map(|k| obj.get(*k).cloned()).collect();
    for k in KEYS {
        obj.remove(k);
    }
    if let Some(p) = &pricing {
        obj.insert("pricing".into(), p.block.clone());
        obj.insert("aa_price_source".into(), json!(p.source));
        if let Some(tag) = &p.endpoint {
            obj.insert("aa_price_endpoint".into(), json!(tag));
        }
    }
    Ok(before != KEYS.iter().map(|k| obj.get(*k).cloned()).collect::<Vec<_>>())
}

/// Everything in a config's pricing that `prover-rs` would not use.
fn pricing_faults(name: &str, cfg: &Value) -> Vec<String> {
    let Some(pricing) = cfg.get("pricing") else { return Vec::new() };
    let model = cfg["model"].as_str().unwrap_or("");
    let Some(models) = pricing.as_object() else {
        return vec![format!("{name}: pricing must be keyed by model id, found {pricing}")];
    };
    let mut faults = Vec::new();
    let Some(block) = models.get(model) else {
        // A flat {input, output} block is the shape older provers silently ignore.
        return vec![format!("{name}: pricing has no entry for model `{model}` (keys: {:?})", models.keys().collect::<Vec<_>>())];
    };
    for key in ["input", "output"] {
        if block[key].as_f64().is_none() {
            faults.push(format!("{name}: pricing.{model}.{key} is not a number"));
        }
    }
    if models.values().any(|v| !v.is_object()) {
        faults.push(format!("{name}: pricing values must be objects"));
    }
    match cfg["aa_price_source"].as_str() {
        Some(SOURCE_ENDPOINT) if cfg["aa_price_endpoint"].as_str().is_none_or(str::is_empty) => {
            faults.push(format!("{name}: an OpenRouter endpoint price must name its endpoint (aa_price_endpoint)"));
        }
        Some(SOURCE_ENDPOINT | SOURCE_OPENROUTER | SOURCE_AA) => {}
        _ => faults.push(format!("{name}: priced config lacks a known aa_price_source")),
    }
    faults
}

fn config_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect())
        .unwrap_or_default();
    files.sort();
    files
}

/// Used by `--check` and by the test suite.
fn check_configs(dir: &Path) -> Vec<String> {
    let mut faults = Vec::new();
    for path in config_files(dir) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            Some(cfg) => faults.extend(pricing_faults(&name, &cfg)),
            None => faults.push(format!("{name}: not valid JSON")),
        }
    }
    faults
}

fn endpoints_path(dir: &Path, openrouter_id: &str) -> PathBuf {
    dir.join(format!("{}.json", openrouter_id.replace('/', "__")))
}

fn load_prices(root: &Path) -> Prices {
    let openrouter = std::fs::read(root.join(OPENROUTER_CACHE)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let dir = root.join(ENDPOINTS_CACHE);
    let mut endpoints = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for path in rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")) {
            if let Some(v) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                if let Some(id) = v["id"].as_str() {
                    endpoints.insert(id.to_owned(), v);
                }
            }
        }
    }
    Prices { openrouter, endpoints }
}

fn valid_segment(s: &str) -> bool {
    // `.` is an allowed character but a segment of only dots (`..`) is path traversal.
    !matches!(s, "" | "." | "..")
        && s.len() <= 128
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '@'))
}

/// The only URL this generator ever requests: OpenRouter's endpoint listing for one model.
fn endpoints_url(openrouter_id: &str) -> Result<reqwest::Url, String> {
    let mut parts = openrouter_id.splitn(2, '/');
    let (author, slug) = (parts.next().unwrap_or(""), parts.next().ok_or("model id without a slug")?);
    if !valid_segment(author) || !valid_segment(slug) {
        return Err(format!("unexpected model id `{openrouter_id}`"));
    }
    let mut url = reqwest::Url::parse(OPENROUTER_MODELS_URL).map_err(|e| e.to_string())?;
    url.path_segments_mut().map_err(|_| "OpenRouter base URL")?.pop_if_empty().push(author).push(slug).push("endpoints");
    if url.scheme() != "https" || url.host_str() != Some(OPENROUTER_HOST) {
        return Err("refusing a request to anything but openrouter.ai over https".into());
    }
    Ok(url)
}

async fn fetch_endpoints(client: &reqwest::Client, openrouter_id: &str) -> Result<Value, String> {
    let resp = client.get(endpoints_url(openrouter_id)?).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let endpoints: Vec<Value> = body["data"]["endpoints"]
        .as_array()
        .ok_or("answer has no endpoints array")?
        .iter()
        .map(|e| {
            let p = &e["pricing"];
            json!({
                "provider_name": e["provider_name"],
                "tag": e["tag"],
                "pricing": {"prompt": p["prompt"], "completion": p["completion"], "input_cache_read": p["input_cache_read"], "input_cache_write": p["input_cache_write"]}
            })
        })
        .collect();
    let fetched_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    Ok(json!({"id": openrouter_id, "fetched_ms": fetched_ms, "endpoints": endpoints}))
}

/// `(provider id, model id, model)` for every route the catalog can generate a config for.
fn routes(catalog: &Value) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for m in leftafewthingsout_lib::catalog::models() {
        let routes = m["routes"].as_array().cloned().unwrap_or_default();
        for r in routes {
            if let (Some(pid), Some(mid)) = (r["providerId"].as_str(), r["apiModelId"].as_str()) {
                if catalog["providers"].get(pid).is_some() {
                    out.push((pid.to_owned(), mid.to_owned(), m.clone()));
                }
            }
        }
    }
    out
}

fn describe(pricing: Option<&Priced>) -> String {
    match pricing {
        Some(p) if p.source == SOURCE_ENDPOINT => format!("{} ({} {})", p.block, p.source, p.endpoint.as_deref().unwrap_or("")),
        Some(p) => format!("{} ({})", p.block, p.source),
        None => "none (price unknown)".to_owned(),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("aa_harness_configs: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let (dry_run, reprice, check, fetch, refresh) = (has("--dry-run"), has("--reprice"), has("--check"), has("--fetch-endpoints"), has("--refresh"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let configs_dir = root.join("../../configs/aa");

    if check {
        let faults = check_configs(&configs_dir);
        for f in &faults {
            eprintln!("{f}");
        }
        println!("{} configs checked, {} pricing fault(s)", config_files(&configs_dir).len(), faults.len());
        return Ok(if faults.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }

    let catalog = leftafewthingsout_lib::catalog::catalog();
    let all_routes = routes(&catalog);

    if fetch {
        let dir = root.join(ENDPOINTS_CACHE);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("create endpoints cache directory {}: {e}", dir.display()))?;
        let client = reqwest::Client::builder()
            .user_agent(concat!("leftafewthingsout-aa-harness-configs/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("build reqwest client: {e}"))?;
        let ids: BTreeSet<&str> = all_routes.iter().filter_map(|(_, _, m)| m["openrouterId"].as_str()).collect();
        let (mut fetched, mut cached, mut failed) = (0, 0, 0);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("build tokio runtime: {e}"))?;
        rt.block_on(async {
            for id in ids {
                let path = endpoints_path(&dir, id);
                if path.exists() && !refresh {
                    cached += 1;
                    continue;
                }
                match fetch_endpoints(&client, id).await {
                    Ok(v) => {
                        if !dry_run {
                            let serialized = serde_json::to_string_pretty(&v)
                                .map_err(|e| format!("serialize endpoints for {id}: {e}"))?;
                            std::fs::write(&path, format!("{serialized}\n"))
                                .map_err(|e| format!("write endpoints cache {}: {e}", path.display()))?;
                        }
                        fetched += 1;
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("endpoints for {id}: {e}");
                    }
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            Ok::<(), String>(())
        })?;
        println!("OpenRouter endpoint listings: {fetched} fetched, {cached} cached, {failed} unavailable");
    }

    let prices = load_prices(&root);
    println!(
        "price sources: OpenRouter index {}, {} endpoint listing(s) cached",
        if prices.openrouter.is_some() { "cached" } else { "not cached (OpenRouter routes fall back to the Artificial Analysis estimate)" },
        prices.endpoints.len()
    );
    // Which provider routes have an exact price, so a gap is visible rather than silent.
    let mut coverage: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for (pid, _, m) in &all_routes {
        if pid != "huggingface" && pid != "openrouter" {
            let hit = m["openrouterId"].as_str().is_some_and(|id| prices.endpoint(id, pid).is_some());
            let c = coverage.entry(pid.as_str()).or_insert((0, 0));
            c.1 += 1;
            c.0 += usize::from(hit);
        }
    }
    let gaps: Vec<String> = coverage.iter().filter(|(_, (hit, total))| hit < total).map(|(pid, (hit, total))| format!("{pid} {hit}/{total}")).collect();
    println!(
        "provider routes with an exact OpenRouter endpoint price: {}/{}{}",
        coverage.values().map(|(hit, _)| hit).sum::<usize>(),
        coverage.values().map(|(_, total)| total).sum::<usize>(),
        if gaps.is_empty() { String::new() } else { format!("; without one: {}", gaps.join(", ")) }
    );

    std::fs::create_dir_all(&configs_dir)
        .map_err(|e| format!("create configs directory {}: {e}", configs_dir.display()))?;
    let (mut written, mut repriced, mut unchanged, mut unpriced) = (0, 0, 0, 0);
    for (pid, mid, m) in &all_routes {
        let Some(provider) = catalog["providers"].get(pid) else { continue };
        let name = format!("aa_{}__{pid}", m["slug"].as_str().unwrap_or("").replace('-', "_"));
        let path = configs_dir.join(format!("{name}.json"));
        let pricing = pricing_for(pid, mid, m, &prices);

        if path.exists() {
            if !reprice {
                continue;
            }
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("read config {}: {e}", path.display()))?;
            let mut cfg: Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("parse config {}: {e}", path.display()))?;
            let note = describe(pricing.as_ref());
            if apply_pricing(&mut cfg, pricing).map_err(|e| format!("{name}: {e}"))? {
                repriced += 1;
                println!("{} {name}: pricing -> {note}", if dry_run { "would reprice" } else { "repriced" });
                if !dry_run {
                    let serialized = serde_json::to_string_pretty(&cfg)
                        .map_err(|e| format!("serialize config {name}: {e}"))?;
                    std::fs::write(&path, format!("{serialized}\n"))
                        .map_err(|e| format!("write config {}: {e}", path.display()))?;
                }
            } else {
                unchanged += 1;
            }
            continue;
        }

        let wire = wire_of(provider);
        let chat_path = provider["chatPath"].as_str().filter(|c| c.starts_with('/')).unwrap_or("/chat/completions");
        let base = match wire {
            "anthropic" => format!("{}/messages", provider["baseUrl"].as_str().unwrap_or("")),
            "gemini" => format!("https://generativelanguage.googleapis.com/v1beta/models/{mid}:generateContent"),
            _ => format!("{}{chat_path}", provider["baseUrl"].as_str().unwrap_or("")),
        };
        let mut cfg = json!({
            "name": name,
            "provider": wire,
            "model": mid,
            "api_key_env": provider["envVar"].as_str().unwrap_or("API_KEY"),
            "max_iters": 3,
            "max_output_tokens": 4096,
            "token_cap_per_problem": 30000,
            "lean_timeout_sec": 240,
            "aa_intelligence_index": m["intelligenceIndex"].as_f64().unwrap_or(0.0),
            "aa_slug": m["slug"].as_str().unwrap_or(""),
            "aa_creator": m["creator"].as_str().unwrap_or(""),
            "aa_is_open_weights": m["isOpenWeights"].as_bool().unwrap_or(false),
            "aa_id_source": m_route_id_source(m, mid),
            "notes": format!("Artificial Analysis leaderboard route via {} ({}); id source: {}", provider["name"].as_str().unwrap_or(pid), pid, m_route_id_source(m, mid)),
            "base_url": base,
        });
        let known = pricing.is_some();
        apply_pricing(&mut cfg, pricing).map_err(|e| format!("{name}: {e}"))?;
        unpriced += usize::from(!known);
        if !dry_run {
            let serialized = serde_json::to_string_pretty(&cfg)
                .map_err(|e| format!("serialize config {name}: {e}"))?;
            std::fs::write(&path, format!("{serialized}\n"))
                .map_err(|e| format!("write config {}: {e}", path.display()))?;
        }
        written += 1;
    }
    let reprice_note = if reprice { format!(", {} {repriced} existing ones, {unchanged} already current", if dry_run { "would reprice" } else { "repriced" }) } else { String::new() };
    println!(
        "{} {written} configs to {} ({unpriced} without a known price){reprice_note}",
        if dry_run { "would write" } else { "wrote" },
        configs_dir.display()
    );
    let faults = if dry_run { Vec::new() } else { check_configs(&configs_dir) };
    if !faults.is_empty() {
        for f in &faults {
            eprintln!("{f}");
        }
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

/// Why this route's model id is what it is (`openrouter-exact`, `huggingface`, …).
fn m_route_id_source(m: &Value, model_id: &str) -> String {
    m["routes"].as_array().into_iter().flatten().find(|r| r["apiModelId"].as_str() == Some(model_id)).and_then(|r| r["idSource"].as_str()).unwrap_or("").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aa_model(input: Option<f64>, output: Option<f64>, cache: Option<f64>) -> Value {
        json!({"openrouterId": null, "price1mInputTokens": input, "price1mOutputTokens": output, "cacheHitPrice": cache})
    }

    fn openrouter_index() -> Value {
        json!({"data": [
            {"id": "openai/gpt-5.5-pro", "pricing": {"prompt": "0.00003", "completion": "0.00018", "input_cache_read": null, "input_cache_write": null}},
            {"id": "qwen/qwen3-next-80b-a3b-instruct", "pricing": {"prompt": "0.00000009", "completion": "0.0000011", "input_cache_read": "0.00000001", "input_cache_write": "0"}},
            {"id": "free/model", "pricing": {"prompt": "0", "completion": "0"}},
            {"id": "deepseek/deepseek-v4.1-flash", "pricing": {"prompt": "0.00000005", "completion": "0.00000024"}}
        ]})
    }

    fn endpoint_listings() -> BTreeMap<String, Value> {
        [(
            "deepseek/deepseek-v4.1-flash".to_owned(),
            json!({"id": "deepseek/deepseek-v4.1-flash", "endpoints": [
                {"provider_name": "Wafer", "tag": "wafer/us", "pricing": {"prompt": "0.00000005", "completion": "0.00000024", "input_cache_read": "0.000000024", "input_cache_write": null}},
                {"provider_name": "DeepInfra", "tag": "deepinfra/fp8/flex", "pricing": {"prompt": "0.000000112", "completion": "0.000000336", "input_cache_read": "0.0000000034", "input_cache_write": null}},
                {"provider_name": "DeepInfra", "tag": "deepinfra/fp8", "pricing": {"prompt": "0.00000017", "completion": "0.00000051", "input_cache_read": "0.0000000034", "input_cache_write": "0.00000002"}},
                {"provider_name": "DeepInfra", "tag": "deepinfra", "pricing": {"prompt": "0.0000002", "completion": "0.0000006", "input_cache_read": "0.0000000034", "input_cache_write": "0.000000025"}},
                {"provider_name": "Fireworks", "tag": "fireworks/fp8", "pricing": {"prompt": "0.00000016", "completion": "0.00000048", "input_cache_read": null, "input_cache_write": null}},
                {"provider_name": "Fireworks", "tag": "fireworks/serverless", "pricing": {"prompt": "not-a-price", "completion": "0.0000005", "input_cache_read": null, "input_cache_write": null}}
            ]}),
        )]
        .into_iter()
        .collect()
    }

    fn prices() -> Prices {
        Prices { openrouter: Some(openrouter_index()), endpoints: endpoint_listings() }
    }

    #[test]
    fn openrouter_routes_take_the_published_model_price_per_million_tokens() {
        let p = prices();
        let got = pricing_for("openrouter", "openai/gpt-5.5-pro", &aa_model(None, None, None), &p).unwrap();
        assert_eq!(got, Priced { block: json!({"openai/gpt-5.5-pro": {"input": 30, "output": 180}}), source: SOURCE_OPENROUTER, endpoint: None });
        let got = pricing_for("openrouter", "qwen/qwen3-next-80b-a3b-instruct", &aa_model(None, None, None), &p).unwrap();
        assert_eq!(got.block, json!({"qwen/qwen3-next-80b-a3b-instruct": {"input": 0.09, "cache_write": 0, "cache_read": 0.01, "output": 1.1}}));
        // A genuinely free endpoint stays 0 — only an *unknown* price is dropped.
        let got = pricing_for("openrouter", "free/model", &aa_model(Some(9.0), Some(9.0), None), &p).unwrap();
        assert_eq!(got.block, json!({"free/model": {"input": 0, "output": 0}}));
    }

    #[test]
    fn provider_routes_take_their_own_endpoint_price_standard_tag_first() {
        let p = prices();
        let model = json!({"openrouterId": "deepseek/deepseek-v4.1-flash", "price1mInputTokens": 0.14, "price1mOutputTokens": 0.42});
        // DeepInfra's standard tag wins over its cheaper flex variant; the estimate is not used.
        let got = pricing_for("deepinfra", "deepseek/deepseek-v4.1-flash", &model, &p).unwrap();
        assert_eq!(
            got,
            Priced {
                block: json!({"deepseek/deepseek-v4.1-flash": {"input": 0.2, "cache_read": 0.0034, "cache_write": 0.025, "output": 0.6}}),
                source: SOURCE_ENDPOINT,
                endpoint: Some("deepinfra".into())
            }
        );
        // A provider with no listing (or one whose listing has no usable price) has no exact
        // price: the model estimate is used and labelled as such.
        let got = pricing_for("baidu", "deepseek/deepseek-v4.1-flash", &model, &p).unwrap();
        assert_eq!((got.block, got.source), (json!({"deepseek/deepseek-v4.1-flash": {"input": 0.14, "output": 0.42}}), SOURCE_AA));
        // Fireworks: the serverless endpoint carries no input price, so its fp8 endpoint is used.
        let got = pricing_for("fireworks", "deepseek/deepseek-v4.1-flash", &model, &p).unwrap();
        assert_eq!((got.source, got.endpoint.as_deref()), (SOURCE_ENDPOINT, Some("fireworks/fp8")));
        // Hugging Face is not an OpenRouter provider: always the model estimate or unknown.
        let got = pricing_for("huggingface", "org/repo", &model, &p).unwrap();
        assert_eq!(got.source, SOURCE_AA);
    }

    /// The config's `google` route is AI Studio. When OpenRouter lists a model under both AI
    /// Studio and plain "Google" (Vertex), the AI Studio price is the route's own.
    #[test]
    fn the_first_matching_provider_name_wins_over_a_cheaper_later_one() {
        let mut p = prices();
        p.endpoints.insert(
            "google/gemini-x".into(),
            json!({"id": "google/gemini-x", "endpoints": [
                {"provider_name": "Google", "tag": "google-vertex", "pricing": {"prompt": "0.0000005", "completion": "0.000002"}},
                {"provider_name": "Google AI Studio", "tag": "google-ai-studio", "pricing": {"prompt": "0.000001", "completion": "0.000004"}}
            ]}),
        );
        let model = json!({"openrouterId": "google/gemini-x", "price1mInputTokens": 9.0, "price1mOutputTokens": 9.0});
        let got = pricing_for("google", "gemini-x", &model, &p).unwrap();
        assert_eq!((got.block, got.endpoint.as_deref()), (json!({"gemini-x": {"input": 1, "output": 4}}), Some("google-ai-studio")));
        // Only the Vertex listing: still that provider's own listed price, never a guess.
        p.endpoints.get_mut("google/gemini-x").unwrap()["endpoints"].as_array_mut().unwrap().remove(1);
        let got = pricing_for("google", "gemini-x", &model, &p).unwrap();
        assert_eq!(got.endpoint.as_deref(), Some("google-vertex"));
    }

    #[test]
    fn a_model_listed_at_zero_is_unknown_not_free() {
        let p = prices();
        assert_eq!(pricing_for("huggingface", "org/repo", &aa_model(Some(0.0), Some(0.0), None), &p), None, "a $0 model price is not a route price");
        assert_eq!(pricing_for("huggingface", "org/repo", &aa_model(None, None, None), &p), None);
        assert_eq!(pricing_for("huggingface", "org/repo", &aa_model(Some(1.0), None, None), &p), None);
        // A listed $0 stays 0 only when a route source quotes it (see the OpenRouter tests).
    }

    #[test]
    fn estimates_take_the_artificial_analysis_price_when_no_route_price_exists() {
        let p = prices();
        let model = json!({"openrouterId": null, "price1mInputTokens": 1.0, "price1mOutputTokens": 3.0, "cacheHitPrice": 0.03});
        let got = pricing_for("deepinfra", "org/repo", &model, &p).unwrap();
        assert_eq!(got, Priced { block: json!({"org/repo": {"input": 1, "cache_read": 0.03, "output": 3}}), source: SOURCE_AA, endpoint: None });
        // OpenRouter id missing from the cached index: the estimate, labelled.
        let got = pricing_for("openrouter", "vendor/not-in-index", &model, &p).unwrap();
        assert_eq!(got.source, SOURCE_AA);
        // No cached index at all.
        let bare = Prices { openrouter: None, endpoints: BTreeMap::new() };
        let got = pricing_for("openrouter", "openai/gpt-5.5-pro", &model, &bare).unwrap();
        assert_eq!(got.source, SOURCE_AA);
    }

    #[test]
    fn apply_pricing_is_keyed_by_the_config_model_and_reports_changes() {
        let mut cfg = json!({"model": "m", "pricing": {"input": 1, "output": 3}});
        let priced = Priced { block: json!({"m": {"input": 1, "output": 3}}), source: SOURCE_AA, endpoint: None };
        assert_eq!(apply_pricing(&mut cfg, Some(priced.clone())), Ok(true));
        assert_eq!(cfg["pricing"], json!({"m": {"input": 1, "output": 3}}));
        assert_eq!(cfg["aa_price_source"], SOURCE_AA);
        assert!(cfg.get("aa_price_endpoint").is_none());
        // Same values again: no change, so --reprice leaves the file alone.
        assert_eq!(apply_pricing(&mut cfg, Some(priced.clone())), Ok(false));
        let with_endpoint = Priced { endpoint: Some("deepinfra".into()), ..priced };
        assert_eq!(apply_pricing(&mut cfg, Some(with_endpoint)), Ok(true));
        assert_eq!(cfg["aa_price_endpoint"], "deepinfra");
        assert_eq!(apply_pricing(&mut cfg, None), Ok(true));
        assert!(cfg.get("pricing").is_none() && cfg.get("aa_price_source").is_none() && cfg.get("aa_price_endpoint").is_none());
        let mut non_obj = json!(["not", "an", "object"]);
        assert!(apply_pricing(&mut non_obj, None).is_err());
    }

    #[test]
    fn pricing_faults_catch_the_shapes_the_prover_ignores() {
        let ok = json!({"model": "m", "pricing": {"m": {"input": 1, "output": 3}}, "aa_price_source": "openrouter"});
        assert!(pricing_faults("ok.json", &ok).is_empty());
        assert!(pricing_faults("none.json", &json!({"model": "m"})).is_empty());
        assert!(!pricing_faults("flat.json", &json!({"model": "m", "pricing": {"input": 1, "output": 3}})).is_empty());
        assert!(!pricing_faults("other-key.json", &json!({"model": "m", "pricing": {"other": {"input": 1, "output": 3}}})).is_empty());
        assert!(!pricing_faults("no-output.json", &json!({"model": "m", "pricing": {"m": {"input": 1}}, "aa_price_source": "x"})).is_empty());
        assert!(!pricing_faults("no-source.json", &json!({"model": "m", "pricing": {"m": {"input": 1, "output": 3}}})).is_empty());
        assert!(!pricing_faults("bad-source.json", &json!({"model": "m", "pricing": {"m": {"input": 1, "output": 3}}, "aa_price_source": "vibes"})).is_empty());
        let endpoint = json!({"model": "m", "pricing": {"m": {"input": 1, "output": 3}}, "aa_price_source": SOURCE_ENDPOINT, "aa_price_endpoint": "deepinfra"});
        assert!(pricing_faults("endpoint.json", &endpoint).is_empty());
        assert!(!pricing_faults("no-tag.json", &json!({"model": "m", "pricing": {"m": {"input": 1, "output": 3}}, "aa_price_source": SOURCE_ENDPOINT})).is_empty());
    }

    #[test]
    fn only_openrouter_is_ever_contacted() {
        let url = endpoints_url("deepseek/deepseek-v4.1-flash").unwrap();
        assert_eq!(url.as_str(), "https://openrouter.ai/api/v1/models/deepseek/deepseek-v4.1-flash/endpoints");
        for id in ["../models", "deepseek", "deepseek/../x", "deepseek/v4?x=1", "deepseek/v4 flash", "", "https://evil.example/a"] {
            assert!(endpoints_url(id).is_err(), "{id:?} must not build a URL");
        }
    }

    /// The committed configs must all be costed by `prover-rs`. Skips when `configs/aa` is not
    /// checked out next to the crate.
    #[test]
    fn every_config_price_is_readable_by_the_prover() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../configs/aa");
        if !dir.is_dir() {
            return;
        }
        assert!(config_files(&dir).len() >= 340, "configs/aa looks truncated");
        let faults = check_configs(&dir);
        assert!(faults.is_empty(), "{}", faults.join("\n"));
    }
}
