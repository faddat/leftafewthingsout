//! BYO-LLM Lean drafting over the Artificial Analysis catalog.
//!
//! The mobile app knew nine providers. Here every model in [`crate::catalog`] (218 releases,
//! 60 creators) is callable through its API routes: OpenRouter mirrors, Hugging Face router
//! ids, first-party APIs (OpenAI, Anthropic, Gemini, Qwen, Mistral, …) and any
//! OpenAI-compatible host (DeepInfra, Fireworks, Together, Groq, …). The nine legacy presets
//! keep their ids, defaults and OAuth endpoints so existing accounts keep working.
//!
//! Security invariant: credentials live in the OS keychain ([`crate::secrets`]) and are only
//! ever sent to the provider's own endpoint — never to the hub, never into a log line.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const SYSTEM_PROMPT: &str = "You are a Lean 4.33.1 + Mathlib theorem prover following the leftafewthingsout protocol.\nGiven a Left to Solve Lean 4 statement:\n1. If it is a famous unsolved open research conjecture (e.g., RH, Collatz, Goldbach, P vs NP, odd perfect numbers) with no short Mathlib proof or genuine finite counterexample, respond ONLY with: SKIP_OPEN_CONJECTURE\n2. Otherwise, output ONLY a complete, genuine Lean 4 proof or disproof file in a ```lean ... ``` block (keeping the exact namespace and theorem signature) using ONLY standard axioms [propext, Classical.choice, Quot.sound].\nSTRICTLY FORBIDDEN: sorry, admit, axiom, #eval, native_decide, unsafe, or Lean-convention loopholes (x/0=0, Nat subtraction truncation).";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    ApiKey,
    OAuthPkce,
    CompanionSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wire {
    OpenAiCompat,
    Anthropic,
    Gemini,
    AntigravityBridge,
}

/// How a provider expects its credential (catalog `auth` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialHeader {
    Bearer,
    XApiKey,
    ApiKey,
    XGoogApiKey,
    None,
}

/// A resolved, ready-to-call endpoint. `headers` carries the credential: never log this struct.
#[derive(Clone)]
pub struct LlmRoute {
    pub provider_id: String,
    pub provider_name: String,
    pub wire: Wire,
    /// Model id as the provider's API spells it (differs from the AA slug).
    pub model: String,
    pub endpoint: String,
    pub headers: Vec<(String, String)>,
}

impl std::fmt::Debug for LlmRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmRoute")
            .field("provider_id", &self.provider_id)
            .field("wire", &self.wire)
            .field("model", &self.model)
            .field("endpoint", &"[redacted]")
            .field("header_count", &self.headers.len())
            .finish()
    }
}

// ───────────────────────────── legacy presets ─────────────────────────────

pub struct LegacyPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub badge: &'static str,
    pub wire: Wire,
    pub default_base_url: &'static str,
    pub default_model: &'static str,
    pub recommended_models: &'static [&'static str],
    pub oauth_authorize_url: Option<&'static str>,
    pub oauth_token_url: Option<&'static str>,
    pub oauth_scopes: &'static [&'static str],
    pub console_key_url: &'static str,
}

pub const LEGACY_PRESETS: &[LegacyPreset] = &[
    LegacyPreset {
        id: "antigravity",
        name: "Antigravity",
        badge: "AGY",
        wire: Wire::AntigravityBridge,
        default_base_url: "https://antigravity.google/api/v1",
        default_model: "gemini-neon-medium",
        recommended_models: &["gemini-neon-medium", "gemini-hydrogen-medium", "gemini-carbon-medium"],
        oauth_authorize_url: Some("https://accounts.google.com/o/oauth2/v2/auth"),
        oauth_token_url: Some("https://oauth2.googleapis.com/token"),
        oauth_scopes: &["openid", "email", "https://www.googleapis.com/auth/generative-language.retriever"],
        console_key_url: "https://antigravity.google",
    },
    LegacyPreset {
        id: "google",
        name: "Google / Gemini",
        badge: "G",
        wire: Wire::Gemini,
        default_base_url: "https://generativelanguage.googleapis.com/v1beta",
        default_model: "gemini-2.5-pro",
        recommended_models: &["gemini-2.5-pro", "gemini-2.5-flash"],
        oauth_authorize_url: Some("https://accounts.google.com/o/oauth2/v2/auth"),
        oauth_token_url: Some("https://oauth2.googleapis.com/token"),
        oauth_scopes: &["openid", "email", "https://www.googleapis.com/auth/generative-language"],
        console_key_url: "https://aistudio.google.com/apikey",
    },
    LegacyPreset {
        id: "grok",
        name: "Grok (xAI)",
        badge: "X",
        wire: Wire::OpenAiCompat,
        default_base_url: "https://api.x.ai/v1",
        default_model: "grok-4",
        recommended_models: &["grok-4", "grok-3-mini"],
        oauth_authorize_url: Some("https://accounts.x.ai/oauth2/authorize"),
        oauth_token_url: Some("https://accounts.x.ai/oauth2/token"),
        oauth_scopes: &["inference:write", "profile"],
        console_key_url: "https://console.x.ai",
    },
    LegacyPreset {
        id: "deepseek",
        name: "DeepSeek",
        badge: "DS",
        wire: Wire::OpenAiCompat,
        default_base_url: "https://api.deepseek.com/v1",
        default_model: "deepseek-reasoner",
        recommended_models: &["deepseek-reasoner", "deepseek-chat"],
        oauth_authorize_url: None,
        oauth_token_url: None,
        oauth_scopes: &[],
        console_key_url: "https://platform.deepseek.com/api_keys",
    },
    LegacyPreset {
        id: "kimi",
        name: "Kimi (Moonshot)",
        badge: "K",
        wire: Wire::OpenAiCompat,
        default_base_url: "https://api.moonshot.ai/v1",
        default_model: "kimi-k2-thinking",
        recommended_models: &["kimi-k2-thinking", "kimi-k2.5", "moonshot-v1-128k"],
        oauth_authorize_url: Some("https://platform.moonshot.ai/oauth/authorize"),
        oauth_token_url: None,
        oauth_scopes: &[],
        console_key_url: "https://platform.moonshot.ai/console/api-keys",
    },
    LegacyPreset {
        id: "muse",
        name: "Muse",
        badge: "M",
        wire: Wire::OpenAiCompat,
        default_base_url: "https://api.muse.ai/v1",
        default_model: "muse-math-reasoner",
        recommended_models: &["muse-math-reasoner", "muse-pro"],
        oauth_authorize_url: Some("https://muse.ai/oauth/authorize"),
        oauth_token_url: Some("https://api.muse.ai/oauth/token"),
        oauth_scopes: &["inference"],
        console_key_url: "https://muse.ai/settings/api",
    },
    LegacyPreset {
        id: "anthropic",
        name: "Claude",
        badge: "C",
        wire: Wire::Anthropic,
        default_base_url: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-4-6",
        recommended_models: &["claude-sonnet-4-6", "claude-opus-4-6"],
        oauth_authorize_url: None,
        oauth_token_url: None,
        oauth_scopes: &[],
        console_key_url: "https://console.anthropic.com/settings/keys",
    },
    LegacyPreset {
        id: "openai",
        name: "OpenAI",
        badge: "OA",
        wire: Wire::OpenAiCompat,
        default_base_url: "https://api.openai.com/v1",
        default_model: "o3",
        recommended_models: &["o3", "gpt-4.1"],
        oauth_authorize_url: None,
        oauth_token_url: None,
        oauth_scopes: &[],
        console_key_url: "https://platform.openai.com/api-keys",
    },
    LegacyPreset {
        id: "openrouter",
        name: "OpenRouter (1-Tap OAuth)",
        badge: "OR",
        wire: Wire::OpenAiCompat,
        default_base_url: "https://openrouter.ai/api/v1",
        default_model: "deepseek/deepseek-r1",
        recommended_models: &[
            "deepseek/deepseek-r1",
            "moonshotai/kimi-k2",
            "x-ai/grok-4",
            "google/gemini-2.5-pro",
            "qwen/qwq-32b",
        ],
        oauth_authorize_url: Some("https://openrouter.ai/auth"),
        oauth_token_url: Some("https://openrouter.ai/api/v1/auth/keys"),
        oauth_scopes: &[],
        console_key_url: "https://openrouter.ai/settings/keys",
    },
];

pub fn legacy_preset(id: &str) -> Option<&'static LegacyPreset> {
    LEGACY_PRESETS.iter().find(|p| p.id == id)
}

// ───────────────────────────── prompt shaping ─────────────────────────────

pub fn has_sorry_before_main(stmt: &str) -> bool {
    match stmt.find("theorem main") {
        None => true,
        Some(idx) => {
            let prefix = &stmt[..idx];
            prefix.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|w| matches!(w, "sorry" | "admit" | "axiom"))
        }
    }
}

fn without_thinking(raw: &str) -> std::borrow::Cow<'_, str> {
    let Some(first) = raw.find("<think>") else {
        return std::borrow::Cow::Borrowed(raw);
    };
    let mut output = String::with_capacity(raw.len());
    output.push_str(&raw[..first]);
    let mut rest = &raw[first..];
    while let Some(ch) = rest.chars().next() {
        output.push(ch);
        rest = &rest[ch.len_utf8()..];
        if output.ends_with("<think>") {
            output.truncate(output.len() - "<think>".len());
            // Checking the output suffix also catches tags formed across a
            // removed block, e.g. <thi<think>...</think>nk>...</think>.
            let Some(end) = rest.find("</think>") else {
                break;
            };
            rest = &rest[end + "</think>".len()..];
        }
    }
    std::borrow::Cow::Owned(output)
}

/// Pull the Lean 4 file out of a model reply, or `None` when the model declined / cheated.
pub fn extract_lean_code(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains("SKIP_OPEN_CONJECTURE") {
        return None;
    }
    // Strip <think>…</think> reasoning blocks emitted by DeepSeek-R1 / Kimi-Thinking / QwQ.
    let cleaned = without_thinking(raw);
    let cleaned = cleaned.trim();
    // ```lean … ``` fence (optional language tag), else the whole reply.
    let code = match cleaned.find("```") {
        Some(start) => match cleaned[start + 3..].find("```") {
            Some(rel) => {
                let body = &cleaned[start + 3..start + 3 + rel];
                let body = match body.find('\n') {
                    Some(nl) if body[..nl].trim().eq_ignore_ascii_case("lean") || body[..nl].trim().eq_ignore_ascii_case("lean4") => &body[nl + 1..],
                    _ => body,
                };
                body.trim()
            }
            None => cleaned,
        },
        None => cleaned,
    };
    if !(code.contains("theorem main") || code.contains("OMA.solution") || code.contains("OMA.disproof")) {
        return None;
    }
    if code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|word| matches!(word, "sorry" | "admit" | "native_decide" | "unsafe")) {
        return None;
    }
    if code.lines().any(|l| l.trim_start().starts_with("axiom ") || l.trim_start().starts_with("#eval")) {
        return None;
    }
    Some(code.to_string())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProblemCandidate {
    pub id: String,
    pub liquid_points: f64,
    pub statement: String,
    pub code_lines: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairContext {
    pub attempt_number: u32,
    pub previous_lean_code: String,
    pub compiler_feedback: String,
}

pub fn build_prover_user_prompt(problem: &ProblemCandidate, repair: Option<&RepairContext>) -> String {
    match repair {
        None => format!(
            "Problem ID: {} ({} liquid pts)\n\n```lean\n{}\n```\n\nScreen this statement. If tractable, provide the complete Lean 4 proof (or OMA.disproof); otherwise reply SKIP_OPEN_CONJECTURE.",
            problem.id, fmt_points(problem.liquid_points), problem.statement
        ),
        Some(r) => format!(
            "Problem ID: {} — Lean 4.33.1 Repair Attempt {}\n\nOriginal Statement:\n```lean\n{}\n```\n\nYour Previous Attempt:\n```lean\n{}\n```\n\nExact Lean 4.33.1 Compiler Error Output:\n```text\n{}\n```\n\nFix the exact Lean compiler errors above and return the complete corrected Lean 4 file inside ```lean ... ```.",
            problem.id,
            r.attempt_number,
            problem.statement,
            r.previous_lean_code,
            tail(&r.compiler_feedback, 2400)
        ),
    }
}

fn fmt_points(p: f64) -> String {
    if (p - p.round()).abs() < f64::EPSILON {
        format!("{}", p as i64)
    } else {
        format!("{p}")
    }
}

fn tail(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 { return &s[s.len()..]; }
    let start = s.char_indices().rev().nth(max_chars - 1).map(|(i, _)| i).unwrap_or(0);
    &s[start..]
}

// ───────────────────────────── route resolution ─────────────────────────────

/// Resolve a catalog / legacy provider + model id into a concrete endpoint.
///
/// `api_model_id` is the id the provider's API expects (`routes[].apiModelId` in the catalog,
/// or any model string for a legacy preset). `base_url` overrides the provider default
/// (required for template / self-hosted providers such as Azure AI Foundry).
pub fn resolve_route(
    provider_id: &str,
    api_model_id: &str,
    base_url: Option<&str>,
    credential: &str,
    auth: AuthMethod,
) -> Result<LlmRoute, String> {
    let model = api_model_id.trim();
    if model.is_empty() {
        return Err("model id is required".into());
    }
    let cred = credential.trim();
    let catalog = crate::catalog::catalog();
    let providers = catalog["providers"].as_object().ok_or("catalog providers missing")?;

    let (provider_name, wire, mut default_base, cred_header, extra_headers, mut model) = if let Some(p) =
        legacy_preset(provider_id)
    {
        let cat = providers.get(provider_id);
        let extra = extra_headers_of(cat);
        (
            p.name.to_string(),
            p.wire,
            Some(p.default_base_url.to_string()),
            CredentialHeader::from_catalog(cat.and_then(|c| c["auth"].as_str()), p.wire),
            extra,
            model.to_string(),
        )
    } else if let Some(p) = providers.get(provider_id) {
        let wire = match p["wire"].as_str() {
            Some("anthropic") => Wire::Anthropic,
            Some("gemini") => Wire::Gemini,
            _ => Wire::OpenAiCompat,
        };
        let template = p["baseUrlTemplate"].as_str().unwrap_or("");
        let base = match p["baseUrl"].as_str() {
            Some(b) if !b.is_empty() => Some(b.to_string()),
            _ if !template.is_empty() && !template.contains('<') => Some(template.to_string()),
            _ => None,
        };
        (
            p["name"].as_str().unwrap_or(provider_id).to_string(),
            wire,
            base,
            CredentialHeader::from_catalog(p["auth"].as_str(), wire),
            extra_headers_of(Some(p)),
            model.to_string(),
        )
    } else {
        // Unknown provider: treat it as a self-hosted OpenAI-compatible host with an explicit base URL.
        let base = base_url.filter(|b| !b.trim().is_empty()).ok_or_else(|| {
            format!("unknown provider `{provider_id}`; pass a base URL to use it as an OpenAI-compatible host")
        })?;
        (
            provider_id.to_string(),
            Wire::OpenAiCompat,
            Some(base.to_string()),
            CredentialHeader::Bearer,
            Vec::new(),
            model.to_string(),
        )
    };

    // Antigravity OAuth tokens and `ya29.` bearers go straight to the Gemini API.
    let wire = if wire == Wire::AntigravityBridge && (auth == AuthMethod::OAuthPkce || cred.starts_with("ya29.")) {
        default_base = Some("https://generativelanguage.googleapis.com/v1beta".to_string());
        Wire::Gemini
    } else {
        wire
    };
    if wire == Wire::Gemini && (model.starts_with("gemini-neon") || model.starts_with("gemini-hydrogen")) {
        model = "gemini-2.5-pro".into();
    } else if wire == Wire::Gemini && model.starts_with("gemini-carbon") {
        model = "gemini-2.5-flash".into();
    }

    let base = match base_url.map(str::trim).filter(|b| !b.is_empty()).or(default_base.as_deref()) {
        Some(b) => trim_slashes(b),
        None => return Err(format!("provider `{provider_id}` needs a base URL (its catalog entry is a template)")),
    };
    let chat_path = providers
        .get(provider_id)
        .and_then(|p| p["chatPath"].as_str())
        .filter(|c| c.starts_with('/'))
        .unwrap_or("/chat/completions");

    let mut headers: Vec<(String, String)> = vec![("content-type".into(), "application/json".into())];
    let use_bearer = auth == AuthMethod::OAuthPkce || cred.starts_with("ya29.") || cred_header == CredentialHeader::Bearer;
    match cred_header {
        CredentialHeader::XApiKey if auth != AuthMethod::OAuthPkce => headers.push(("x-api-key".into(), cred.into())),
        CredentialHeader::ApiKey => headers.push(("api-key".into(), cred.into())),
        // Gemini API keys go in a header (not `?key=`) so they never end up in error URLs.
        CredentialHeader::XGoogApiKey if !use_bearer => headers.push(("x-goog-api-key".into(), cred.into())),
        _ if use_bearer && !cred.is_empty() => headers.push(("authorization".into(), format!("Bearer {cred}"))),
        _ => {}
    }
    for (k, v) in extra_headers {
        if !headers.iter().any(|(hk, _)| hk.as_str().eq_ignore_ascii_case(k.as_str())) {
            headers.push((k, v));
        }
    }
    if provider_id == "openrouter" && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-title")) {
        headers.push(("HTTP-Referer".into(), "https://github.com/faddat/leftafewthingsout".into()));
        headers.push(("X-Title".into(), "LeftAFewThingsOut Tauri Prover".into()));
    }

    let endpoint = match wire {
        Wire::Anthropic => {
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            format!("{base}/messages")
        }
        Wire::Gemini => format!("{base}/models/{}:generateContent", encode_path(&model)),
        Wire::OpenAiCompat | Wire::AntigravityBridge => format!("{base}{chat_path}"),
    };
    Ok(LlmRoute { provider_id: provider_id.to_string(), provider_name, wire, model, endpoint, headers })
}

const FREE_OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";
const OPENROUTER_MODELS_ENDPOINT: &str = "https://openrouter.ai/api/v1/models";
pub const FREE_PRICING_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const FREE_PRICING_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MODELS_CATALOG_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPricing {
    pub prompt: String,
    pub completion: String,
    pub request: Option<String>,
}

impl ModelPricing {
    pub fn is_free(&self) -> bool {
        is_zero_price_str(&self.prompt)
            && is_zero_price_str(&self.completion)
            && self.request.as_deref().is_none_or(is_zero_price_str)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeVerificationOutcome {
    /// Verified `prompt == "0"` and `completion == "0"` from live OpenRouter metadata.
    VerifiedLive,
    /// Verified `prompt == "0"` and `completion == "0"` from the in-memory TTL cache.
    VerifiedCached,
    /// Live OpenRouter pricing metadata could not be fetched; fell back to static
    /// `openrouter/free` / `:free` suffix validation (paired with `max_price: 0`).
    OfflineFallback,
}

#[derive(Clone, Debug)]
struct CachedPricingCatalog {
    models: HashMap<String, Option<ModelPricing>>,
    fetched_at: Instant,
}

struct FreePricingCache {
    ttl: Duration,
    inner: std::sync::Mutex<Option<CachedPricingCatalog>>,
}

impl FreePricingCache {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: std::sync::Mutex::new(None),
        }
    }

    fn check_cached(
        &self,
        model: &str,
        now: Instant,
    ) -> Option<Result<FreeVerificationOutcome, String>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.as_ref()?;
        if !now
            .checked_duration_since(entry.fetched_at)
            .is_some_and(|age| age < self.ttl)
        {
            return None;
        }
        Some(validate_model_against_catalog(
            model,
            &entry.models,
            FreeVerificationOutcome::VerifiedCached,
        ))
    }

    fn store(&self, models: HashMap<String, Option<ModelPricing>>, now: Instant) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(CachedPricingCatalog {
            models,
            fetched_at: now,
        });
    }
}

fn global_free_pricing_cache() -> &'static FreePricingCache {
    static CACHE: std::sync::OnceLock<FreePricingCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| FreePricingCache::new(FREE_PRICING_CACHE_TTL))
}

fn price_field_to_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn is_zero_price_str(s: &str) -> bool {
    let s = s.trim();
    let mut saw_zero = false;
    let mut dots = 0u8;
    for b in s.bytes() {
        match b {
            b'0' => saw_zero = true,
            b'.' => {
                dots += 1;
                if dots > 1 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    saw_zero
}

fn parse_openrouter_models_pricing(
    body: &serde_json::Value,
) -> Result<HashMap<String, Option<ModelPricing>>, String> {
    let entries = body["data"]
        .as_array()
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| "OpenRouter models payload missing non-empty data array".to_string())?;
    let mut map = HashMap::with_capacity(entries.len());
    for entry in entries {
        let Some(id) = entry["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let pricing = entry.get("pricing").and_then(|p| {
            let obj = p.as_object()?;
            let prompt = price_field_to_string(obj.get("prompt")?)?;
            let completion = price_field_to_string(obj.get("completion")?)?;
            let request = match obj.get("request") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => Some(price_field_to_string(v)?),
            };
            Some(ModelPricing {
                prompt,
                completion,
                request,
            })
        });
        map.insert(id.to_string(), pricing);
    }
    if map.is_empty() {
        return Err("OpenRouter models payload contained no model entries".into());
    }
    Ok(map)
}

fn validate_model_against_catalog(
    model: &str,
    catalog: &HashMap<String, Option<ModelPricing>>,
    success: FreeVerificationOutcome,
) -> Result<FreeVerificationOutcome, String> {
    if !free_model_id(model) {
        return Err(format!(
            "Free mode requires openrouter/free or an exact :free model ID (got `{model}`)"
        ));
    }
    match catalog.get(model) {
        Some(Some(pricing)) if pricing.is_free() => Ok(success),
        Some(Some(pricing)) => {
            let req_note = pricing
                .request
                .as_deref()
                .map(|r| format!(", request={r}"))
                .unwrap_or_default();
            Err(format!(
                "Refusing free-only request for OpenRouter model `{model}`: live pricing is non-zero (prompt={}, completion={}{req_note})",
                pricing.prompt, pricing.completion
            ))
        }
        Some(None) => Err(format!(
            "Refusing free-only request for OpenRouter model `{model}`: live pricing metadata is missing or invalid"
        )),
        None if model == "openrouter/free" => Ok(success),
        None => Err(format!(
            "Refusing free-only request for OpenRouter model `{model}`: model not found in live OpenRouter pricing catalog"
        )),
    }
}

async fn fetch_openrouter_models_pricing(
    client: &reqwest::Client,
    models_url: &str,
) -> Result<HashMap<String, Option<ModelPricing>>, String> {
    let response = client
        .get(models_url)
        .timeout(FREE_PRICING_FETCH_TIMEOUT)
        .send()
        .await
        .map_err(provider_transport_error)?;
    if !response.status().is_success() {
        return Err(format!(
            "OpenRouter models HTTP {}",
            response.status().as_u16()
        ));
    }
    let bytes = bounded_body(response, MAX_MODELS_CATALOG_BODY_BYTES)
        .await
        .map_err(|error| match error {
            BodyReadError::TooLarge => "OpenRouter models response exceeds 8 MiB limit".into(),
            BodyReadError::Transport(error) => provider_transport_error(error),
        })?;
    let json: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| "OpenRouter models returned invalid JSON".to_string())?;
    parse_openrouter_models_pricing(&json)
}

async fn verify_free_model_with_fetcher<F, Fut>(
    model: &str,
    cache: &FreePricingCache,
    now: Instant,
    fetch: F,
) -> Result<FreeVerificationOutcome, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<HashMap<String, Option<ModelPricing>>, String>>,
{
    if !free_model_id(model) {
        return Err(format!(
            "Free mode requires openrouter/free or an exact :free model ID (got `{model}`)"
        ));
    }
    if let Some(cached) = cache.check_cached(model, now) {
        return cached;
    }
    match fetch().await {
        Ok(catalog) => {
            let verdict = validate_model_against_catalog(
                model,
                &catalog,
                FreeVerificationOutcome::VerifiedLive,
            );
            cache.store(catalog, now);
            verdict
        }
        Err(_) => {
            // Clean offline fallback: `free_model_id(model)` already verified exact
            // `openrouter/free` or `owner/name:free` syntax, and `enforce_free_request`
            // pins `allow_fallbacks: false` and `max_price: 0`.
            Ok(FreeVerificationOutcome::OfflineFallback)
        }
    }
}

async fn verify_free_model_with_cache(
    model: &str,
    cache: &FreePricingCache,
    client: &reqwest::Client,
    models_url: &str,
    now: Instant,
) -> Result<FreeVerificationOutcome, String> {
    verify_free_model_with_fetcher(model, cache, now, || {
        fetch_openrouter_models_pricing(client, models_url)
    })
    .await
}

/// Verify that an OpenRouter free-tier model currently advertises zero prompt and
/// completion pricing, backed by a 15-minute in-memory TTL cache with offline fallback
/// to static `openrouter/free` / `:free` validation.
pub async fn verify_free_model_pricing(model: &str) -> Result<FreeVerificationOutcome, String> {
    let client = provider_http_client()?;
    verify_free_model_with_cache(
        model,
        global_free_pricing_cache(),
        client,
        OPENROUTER_MODELS_ENDPOINT,
        Instant::now(),
    )
    .await
}

fn free_model_id(model: &str) -> bool {
    if model == "openrouter/free" {
        return true;
    }
    if model.len() > 200 {
        return false;
    }
    let Some(base) = model.strip_suffix(":free") else {
        return false;
    };
    let Some((owner, name)) = base.split_once('/') else {
        return false;
    };
    let slug = |part: &str| {
        part.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && part
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    slug(owner) && slug(name)
}

/// Route eligibility only; callers separately enforce enabled/cooldown state.
/// Explicit base URL overrides (even empty or canonical ones) are rejected.
pub fn free_eligible(account: &crate::accounts::Account) -> bool {
    account.provider_id == "openrouter"
        && account.auth_method == AuthMethod::ApiKey
        && account.base_url.is_none()
        && free_model_id(&account.model)
}

/// Construct the official free-only route without catalog/override influence.
pub fn free_route(
    account: &crate::accounts::Account,
    credential: &str,
) -> Result<LlmRoute, String> {
    if !free_eligible(account) {
        return Err("Free mode requires an OpenRouter API-key account, an exact free model ID, and no base URL override".into());
    }
    if credential.is_empty() || !credential.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("OpenRouter API key must be a nonempty single header token".into());
    }
    Ok(LlmRoute {
        provider_id: "openrouter".into(),
        provider_name: "OpenRouter".into(),
        wire: Wire::OpenAiCompat,
        model: account.model.clone(),
        endpoint: FREE_OPENROUTER_ENDPOINT.into(),
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("authorization".into(), format!("Bearer {credential}")),
            (
                "HTTP-Referer".into(),
                "https://github.com/faddat/leftafewthingsout".into(),
            ),
            ("X-Title".into(), "LeftAFewThingsOut Tauri Prover".into()),
        ],
    })
}

fn is_free_route(route: &LlmRoute) -> bool {
    route.provider_id == "openrouter"
        && route.wire == Wire::OpenAiCompat
        && route.endpoint == FREE_OPENROUTER_ENDPOINT
        && free_model_id(&route.model)
}

fn enforce_free_request(route: &LlmRoute, body: &mut serde_json::Value) {
    if is_free_route(route) {
        body["model"] = route.model.clone().into();
        body["provider"] = serde_json::json!({
            "allow_fallbacks": false,
            "max_price": {"prompt": 0, "completion": 0, "request": 0},
        });
        if let Some(object) = body.as_object_mut() {
            object.remove("models");
            object.remove("route");
            object.remove("plugins");
        }
    }
}

fn provider_rate_limited(route: &LlmRoute, status: u16) -> bool {
    status == 429 || (matches!(status, 402 | 403) && is_free_route(route))
}

fn extra_headers_of(p: Option<&serde_json::Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(map) = p.and_then(|p| p["extraHeaders"].as_object()) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                out.push((k.clone(), s.to_string()));
            }
        }
    }
    out
}

fn trim_slashes(s: &str) -> String {
    s.trim_end_matches('/').to_string()
}

/// Percent-encode a model id for a path segment (keeps `:` and `-`).
fn encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl CredentialHeader {
    fn from_catalog(auth: Option<&str>, wire: Wire) -> Self {
        match auth {
            Some("bearer") => CredentialHeader::Bearer,
            Some("api-key") => CredentialHeader::ApiKey,
            Some("x-api-key") => CredentialHeader::XApiKey,
            Some("x-goog-api-key") => CredentialHeader::XGoogApiKey,
            Some("none") => CredentialHeader::None,
            _ => match wire {
                Wire::Anthropic => CredentialHeader::XApiKey,
                Wire::Gemini => CredentialHeader::XGoogApiKey,
                _ => CredentialHeader::Bearer,
            },
        }
    }
}

// ───────────────────────────── calls ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Drafted,
    SkippedOpen,
    RateLimited,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LlmAttemptResult {
    pub problem_id: String,
    pub liquid_points: f64,
    pub status: AttemptStatus,
    pub lean_proof: Option<String>,
    pub tokens_used: u64,
    pub summary: String,
    pub provider_id: String,
    pub model: String,
}

pub fn try_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .user_agent(concat!("leftafewthingsout-tauri/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(180))
                .build()
                .map_err(|_| "Failed to initialize HTTP client".to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn http_client() -> &'static reqwest::Client {
    try_http_client().unwrap_or_else(|_| {
        static FALLBACK: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        FALLBACK.get_or_init(reqwest::Client::default)
    })
}

// Credential-bearing requests use a separate shared pool: redirects must not
// carry custom API-key headers to a different endpoint. Public intake keeps
// its existing redirect behavior through http_client().
fn provider_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            provider_client_builder()
                .build()
                .map_err(|_| "Failed to initialize provider HTTP client".to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn provider_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("leftafewthingsout-tauri/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::none())
}

const MAX_PROVIDER_BODY_BYTES: usize = 2 * 1024 * 1024;

fn provider_transport_error(error: reqwest::Error) -> String {
    // Even a provider-supplied URL or diagnostic can contain credentials.
    // Keep failures useful without copying an untrusted response into logs.
    if error.is_timeout() { "Provider request timed out".into() }
    else if error.is_connect() { "Could not connect to provider".into() }
    else { "Provider request or response failed".into() }
}

enum BodyReadError {
    TooLarge,
    Transport(reqwest::Error),
}

async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, BodyReadError> {
    if response.content_length().is_some_and(|size| size > limit as u64) {
        return Err(BodyReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(BodyReadError::Transport)? {
        if chunk.len() > limit - bytes.len() {
            return Err(BodyReadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn provider_json(response: reqwest::Response) -> Result<serde_json::Value, String> {
    let bytes = bounded_body(response, MAX_PROVIDER_BODY_BYTES).await.map_err(|error| match error {
        BodyReadError::TooLarge => "Provider response exceeds 2 MiB limit".into(),
        BodyReadError::Transport(error) => provider_transport_error(error),
    })?;
    serde_json::from_slice(&bytes).map_err(|_| "Provider returned invalid JSON".into())
}

fn append_parts<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let mut result = String::new();
    for (index, text) in parts.enumerate() {
        if index > 0 { result.push('\n'); }
        result.push_str(text);
    }
    result
}

fn parse_provider_reply(wire: Wire, body: &serde_json::Value) -> (String, u64) {
    let sum = |usage: &serde_json::Value, fields: &[&str]| fields.iter()
        .fold(0u64, |total, field| total.saturating_add(usage[*field].as_u64().unwrap_or(0)));
    match wire {
        Wire::Gemini => {
            let text = append_parts(body["candidates"][0]["content"]["parts"].as_array().into_iter().flatten()
                .filter(|part| part["thought"] != true).filter_map(|part| part["text"].as_str()));
            let usage = &body["usageMetadata"];
            let tokens = usage["totalTokenCount"].as_u64()
                .unwrap_or_else(|| sum(usage, &["promptTokenCount", "candidatesTokenCount", "thoughtsTokenCount"]));
            (text, tokens)
        }
        Wire::Anthropic => {
            let text = append_parts(body["content"].as_array().into_iter().flatten()
                .filter(|part| part["type"] == "text").filter_map(|part| part["text"].as_str()));
            (text, sum(&body["usage"], &["input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]))
        }
        Wire::OpenAiCompat | Wire::AntigravityBridge => {
            let content = &body["choices"][0]["message"]["content"];
            let text = content.as_str().map(str::to_owned).unwrap_or_else(||
                append_parts(content.as_array().into_iter().flatten()
                    .filter(|part| part["type"] == "text" || part["type"] == "output_text")
                    .filter_map(|part| part["text"].as_str())));
            let usage = &body["usage"];
            let tokens = usage["total_tokens"].as_u64()
                .unwrap_or_else(|| sum(usage, &["prompt_tokens", "completion_tokens"]));
            (text, tokens)
        }
    }
}

fn provider_reply_is_truncated(wire: Wire, body: &serde_json::Value) -> bool {
    match wire {
        Wire::Anthropic => body["stop_reason"] == "max_tokens",
        Wire::Gemini => body["candidates"][0]["finishReason"] == "MAX_TOKENS",
        Wire::OpenAiCompat | Wire::AntigravityBridge => body["choices"][0]["finish_reason"] == "length",
    }
}

fn explicit_skip(text: &str) -> bool {
    without_thinking(text).trim() == "SKIP_OPEN_CONJECTURE"
}

/// A smoke call has a fixed prompt, one request and no proof/lease side effects.
pub const SMOKE_OUTPUT_TOKENS: u32 = 128;

#[derive(Debug)]
pub struct SmokeResult {
    pub answered_ok: bool,
    pub tokens_used: u64,
    pub elapsed_ms: u128,
}

fn smoke_request_body(route: &LlmRoute) -> serde_json::Value {
    const PROMPT: &str = "Reply with exactly OK.";
    let mut body = match route.wire {
        Wire::Anthropic => serde_json::json!({
            "model": route.model, "max_tokens": SMOKE_OUTPUT_TOKENS,
            "messages": [{"role": "user", "content": PROMPT}],
        }),
        Wire::Gemini => serde_json::json!({
            "contents": [{"role": "user", "parts": [{"text": PROMPT}]}],
            "generationConfig": {"maxOutputTokens": SMOKE_OUTPUT_TOKENS},
        }),
        Wire::OpenAiCompat | Wire::AntigravityBridge => {
            let mut body = serde_json::json!({
                "model": route.model,
                "messages": [{"role": "user", "content": PROMPT}],
            });
            // OpenAI reasoning models require max_completion_tokens. Other
            // compatible providers use max_tokens; rejection never retries
            // with an uncapped request.
            let key = if route.provider_id == "openai" {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            body[key] = SMOKE_OUTPUT_TOKENS.into();
            body
        }
    };
    enforce_free_request(route, &mut body);
    body
}

/// One bounded call through the strict free-only route; no paid fallback.
pub async fn run_free_smoke(
    account: &crate::accounts::Account,
    credential: &str,
) -> Result<SmokeResult, String> {
    let route = free_route(account, credential)?;
    let client = provider_http_client()?;
    verify_free_model_with_cache(
        &route.model,
        global_free_pricing_cache(),
        client,
        OPENROUTER_MODELS_ENDPOINT,
        Instant::now(),
    )
    .await?;
    smoke_with_client(&route, true, client).await
}

pub async fn run_llm_smoke(route: &LlmRoute, allow_spend: bool) -> Result<SmokeResult, String> {
    if !allow_spend {
        return Err("Smoke requires explicit --allow-spend; provider charges may apply".into());
    }
    let client = provider_http_client()?;
    if is_free_route(route) {
        verify_free_model_with_cache(
            &route.model,
            global_free_pricing_cache(),
            client,
            OPENROUTER_MODELS_ENDPOINT,
            Instant::now(),
        )
        .await?;
    }
    smoke_with_client(route, allow_spend, client).await
}

async fn smoke_with_client(
    route: &LlmRoute,
    allow_spend: bool,
    client: &reqwest::Client,
) -> Result<SmokeResult, String> {
    if !allow_spend {
        return Err("Smoke requires explicit --allow-spend; provider charges may apply".into());
    }
    let started = std::time::Instant::now();
    let mut request = client
        .post(&route.endpoint)
        .timeout(Duration::from_secs(30))
        .json(&smoke_request_body(route));
    for (key, value) in &route.headers {
        if !key.eq_ignore_ascii_case("content-type") {
            request = request.header(key.as_str(), value.as_str());
        }
    }
    let response = request.send().await.map_err(provider_transport_error)?;
    if !response.status().is_success() {
        return Err(format!("Provider HTTP {}", response.status().as_u16()));
    }
    let body = provider_json(response).await?;
    let (answer, tokens_used) = parse_provider_reply(route.wire, &body);
    Ok(SmokeResult {
        answered_ok: !provider_reply_is_truncated(route.wire, &body)
            && without_thinking(&answer).trim() == "OK",
        tokens_used,
        elapsed_ms: started.elapsed().as_millis(),
    })
}

/// One drafting call (or repair call) against a resolved route.
pub async fn run_llm_attempt(
    route: &LlmRoute,
    problem: &ProblemCandidate,
    repair: Option<&RepairContext>,
) -> LlmAttemptResult {
    let client = match provider_http_client() {
        Ok(client) => client,
        Err(error) => {
            let label = format!("{}/{}", route.provider_id, route.model);
            return LlmAttemptResult {
                problem_id: problem.id.clone(),
                liquid_points: problem.liquid_points,
                status: AttemptStatus::Error,
                lean_proof: None,
                tokens_used: 0,
                summary: format!("LLM error ({label}) on {}: {error}", problem.id),
                provider_id: route.provider_id.clone(),
                model: route.model.clone(),
            };
        }
    };
    let free_guard = is_free_route(route)
        .then_some((global_free_pricing_cache(), OPENROUTER_MODELS_ENDPOINT));
    run_llm_attempt_with_client(route, problem, repair, client, free_guard).await
}

async fn run_llm_attempt_with_client(
    route: &LlmRoute,
    problem: &ProblemCandidate,
    repair: Option<&RepairContext>,
    client: &reqwest::Client,
    free_guard: Option<(&FreePricingCache, &str)>,
) -> LlmAttemptResult {
    let user_prompt = build_prover_user_prompt(problem, repair);
    let label = format!("{}/{}", route.provider_id, route.model);
    let result = async {
        if let Some((cache, models_url)) = free_guard {
            verify_free_model_with_cache(
                &route.model,
                cache,
                client,
                models_url,
                Instant::now(),
            )
            .await?;
        }
        let mut body = match route.wire {
            Wire::Anthropic =>
                serde_json::json!({
                    "model": route.model,
                    "max_tokens": 4096,
                    "system": SYSTEM_PROMPT,
                    "messages": [{"role": "user", "content": user_prompt}],
                }),
            Wire::Gemini =>
                serde_json::json!({
                    "systemInstruction": {"parts": [{"text": SYSTEM_PROMPT}]},
                    "contents": [{"role": "user", "parts": [{"text": user_prompt}]}],
                    "generationConfig": {"maxOutputTokens": 4096},
                }),
            Wire::OpenAiCompat | Wire::AntigravityBridge =>
                serde_json::json!({
                    "model": route.model,
                    "messages": [
                        {"role": "system", "content": SYSTEM_PROMPT},
                        {"role": "user", "content": user_prompt},
                    ],
                }),
        };
        enforce_free_request(route, &mut body);
        let mut req = client.post(&route.endpoint).json(&body);
        for (k, v) in &route.headers {
            if !k.eq_ignore_ascii_case("content-type") {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        let resp = req.send().await.map_err(provider_transport_error)?;
        let status = resp.status();
        if provider_rate_limited(route, status.as_u16()) {
            return Ok((String::new(), 0u64, AttemptStatus::RateLimited));
        }
        if !status.is_success() {
            return Err(format!("Provider HTTP {}", status.as_u16()));
        }
        let json = provider_json(resp).await?;
        let (text, tokens) = parse_provider_reply(route.wire, &json);
        let status = if provider_reply_is_truncated(route.wire, &json) { AttemptStatus::Error } else { AttemptStatus::Drafted };
        Ok((text, tokens, status))
    }
    .await;

    match result {
        Ok((_, _, AttemptStatus::RateLimited)) => LlmAttemptResult {
            problem_id: problem.id.clone(),
            liquid_points: problem.liquid_points,
            status: AttemptStatus::RateLimited,
            lean_proof: None,
            tokens_used: 0,
            summary: format!("Provider quota/rate limit on {label} — rotating to next account"),
            provider_id: route.provider_id.clone(),
            model: route.model.clone(),
        },
        Ok((_, tokens, AttemptStatus::Error)) => LlmAttemptResult {
            problem_id: problem.id.clone(),
            liquid_points: problem.liquid_points,
            status: AttemptStatus::Error,
            lean_proof: None,
            tokens_used: tokens,
            summary: format!("Provider output limit reached for {} via {label} ({tokens} tok); incomplete draft not submitted", problem.id),
            provider_id: route.provider_id.clone(),
            model: route.model.clone(),
        },
        Ok((text, tokens, _)) => match extract_lean_code(&text) {
            Some(proof) => LlmAttemptResult {
                problem_id: problem.id.clone(),
                liquid_points: problem.liquid_points,
                status: AttemptStatus::Drafted,
                lean_proof: Some(proof),
                tokens_used: tokens,
                summary: format!("Drafted Lean 4 proof for {} via {label} ({tokens} tok; verification pending)", problem.id),
                provider_id: route.provider_id.clone(),
                model: route.model.clone(),
            },
            None => LlmAttemptResult {
                problem_id: problem.id.clone(),
                liquid_points: problem.liquid_points,
                status: if explicit_skip(&text) { AttemptStatus::SkippedOpen } else { AttemptStatus::Error },
                lean_proof: None,
                tokens_used: tokens,
                summary: if explicit_skip(&text) {
                    format!("Skipped {} as open/untractable via {label} ({tokens} tok)", problem.id)
                } else {
                    format!("No usable Lean proof returned for {} via {label} ({tokens} tok)", problem.id)
                },
                provider_id: route.provider_id.clone(),
                model: route.model.clone(),
            },
        },
        Err(e) => LlmAttemptResult {
            problem_id: problem.id.clone(),
            liquid_points: problem.liquid_points,
            status: AttemptStatus::Error,
            lean_proof: None,
            tokens_used: 0,
            summary: format!("LLM error ({label}) on {}: {e}", problem.id),
            provider_id: route.provider_id.clone(),
            model: route.model.clone(),
        },
    }
}

// ───────────────────────────── problem intake ─────────────────────────────

const MAX_INTAKE_BODY_BYTES: usize = 4 * 1024 * 1024;

const ROOT_QUERIES: &[&str] = &[
    "https://lefttosolve.com/api/problems?status=open&q=-c2&limit=50",
    "https://lefttosolve.com/api/problems?status=open&q=mse-&limit=50",
];
const STATEMENTS_BASE: &str = "https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements";
const PROOFS_BASE: &str = "https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/proofs";

/// Next fresh (404-verified) compact open root, or `None` when the lists are exhausted.
pub async fn fetch_next_compact_root(skip: &mut HashSet<String>) -> Option<ProblemCandidate> {
    let Ok(client) = try_http_client() else { return None };
    for url in ROOT_QUERIES {
        let Ok(resp) = client.get(*url).header("User-Agent", "leftafewthingsout-tauri/2.0").send().await else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(bytes) = bounded_body(resp, MAX_INTAKE_BODY_BYTES).await else { continue };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else { continue };
        let items = json.as_array().or_else(|| json["problems"].as_array()).or_else(|| json["items"].as_array());
        for it in items.into_iter().flatten() {
            let pid = it["id"].as_str().unwrap_or("");
            if pid.is_empty() || skip.contains(pid) || pid == "Erdos128" || pid == "Erdos697" {
                continue;
            }
            if !(pid.starts_with("mo-") || pid.starts_with("mse-") || pid.starts_with("arxiv-") || pid.starts_with("oeis-")) {
                continue;
            }
            let Ok(head) = client.head(format!("{PROOFS_BASE}/{pid}.lean")).send().await else { return None };
            if head.status().as_u16() != 404 {
                // A transient 429/5xx or permission failure does not establish
                // that this problem already has a proof. Leave it retryable
                // and let the caller back off rather than probing every ID.
                if head.status().is_success() {
                    skip.insert(pid.to_string());
                    continue;
                }
                return None;
            }
            let Ok(stmt_resp) = client.get(format!("{STATEMENTS_BASE}/{pid}.lean")).send().await else { continue };
            if !stmt_resp.status().is_success() {
                continue;
            }
            let Ok(bytes) = bounded_body(stmt_resp, MAX_INTAKE_BODY_BYTES).await else { continue };
            let stmt = String::from_utf8_lossy(&bytes).into_owned();
            if has_sorry_before_main(&stmt) {
                skip.insert(pid.to_string());
                continue;
            }
            let code_lines = stmt.lines().filter(|l| !l.trim().is_empty() && !l.trim().starts_with("--")).count();
            if code_lines > 60 {
                skip.insert(pid.to_string());
                continue;
            }
            return Some(ProblemCandidate {
                id: pid.to_string(),
                liquid_points: it["points"].as_f64().unwrap_or(46.0),
                statement: stmt,
                code_lines,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_extract(raw: &str) -> Option<String> {
        if raw.is_empty() || raw.contains("SKIP_OPEN_CONJECTURE") { return None; }
        let mut cleaned = raw.to_string();
        while let Some(a) = cleaned.find("<think>") {
            cleaned = match cleaned[a..].find("</think>") {
                Some(rel) => format!("{}{}", &cleaned[..a], &cleaned[a + rel + "</think>".len()..]),
                None => cleaned[..a].to_string(),
            };
        }
        let cleaned = cleaned.trim();
        let code = match cleaned.find("```") {
            Some(start) => match cleaned[start + 3..].find("```") {
                Some(rel) => {
                    let body = &cleaned[start + 3..start + 3 + rel];
                    let body = match body.find('\n') {
                        Some(nl) if body[..nl].trim().eq_ignore_ascii_case("lean") || body[..nl].trim().eq_ignore_ascii_case("lean4") => &body[nl + 1..],
                        _ => body,
                    };
                    body.trim()
                }
                None => cleaned,
            },
            None => cleaned,
        };
        if !(code.contains("theorem main") || code.contains("OMA.solution") || code.contains("OMA.disproof")) { return None; }
        let word = |w: &str| code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|t| t == w);
        if word("sorry") || word("admit") || word("native_decide") || word("unsafe") { return None; }
        if code.lines().any(|l| l.trim_start().starts_with("axiom ") || l.trim_start().starts_with("#eval")) { return None; }
        Some(code.to_string())
    }

    #[test]
    fn reply_extraction_matches_reference_including_joined_tags() {
        let fragments = ["", "<think>", "</think>", "<thi", "nk>", "λ漢字", "sorry", "\n", "reasoning"];
        for a in fragments { for b in fragments { for c in fragments {
            let raw = format!("{a}<think>{b}</think>{c}\n```lean\ntheorem main : True := by trivial\n```");
            assert_eq!(extract_lean_code(&raw), reference_extract(&raw), "{raw:?}");
        }}}
        for raw in ["<thi<think>x</think>nk>hidden</think>theorem main : True := by trivial", "theorem main : True := by trivial<think>unfinished", "```LEAN4\n theorem main : True := by trivial\n```", "```lean\ntheorem main : True := by unsafe\n```"] {
            assert_eq!(extract_lean_code(raw), reference_extract(raw));
        }
    }

    #[test]
    fn feedback_tail_handles_unicode_and_zero_budget() {
        for text in ["", "plain text", "αβ🙂漢字"] {
            for budget in 0..=12 {
                let expected: String = text.chars().rev().take(budget).collect::<String>().chars().rev().collect();
                assert_eq!(tail(text, budget), expected);
            }
        }
    }

    #[test]
    fn provider_parsing_preserves_answers_and_total_usage() {
        let anthropic = serde_json::json!({"content":[{"type":"thinking","text":"not answer"},{"type":"text","text":"part one"},{"type":"text","text":"part two"}],"usage":{"input_tokens":10,"output_tokens":20,"cache_creation_input_tokens":30,"cache_read_input_tokens":40}});
        assert_eq!(parse_provider_reply(Wire::Anthropic, &anthropic), ("part one\npart two".into(), 100));
        let gemini = serde_json::json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"not answer"},{"text":"answer"}]}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":20,"thoughtsTokenCount":30}});
        assert_eq!(parse_provider_reply(Wire::Gemini, &gemini), ("answer".into(), 60));
        let openai = serde_json::json!({"choices":[{"message":{"content":[{"type":"text","text":"answer"},{"type":"image_url","text":"ignore"}],"reasoning_content":"not answer"}}],"usage":{"prompt_tokens":12,"completion_tokens":34}});
        assert_eq!(parse_provider_reply(Wire::OpenAiCompat, &openai), ("answer".into(), 46));
        let total = serde_json::json!({"choices":[{"message":{"content":"answer"}}],"usage":{"total_tokens":50,"prompt_tokens":12,"completion_tokens":34}});
        assert_eq!(parse_provider_reply(Wire::OpenAiCompat, &total), ("answer".into(), 50));
        let overflow = serde_json::json!({"usage":{"input_tokens":u64::MAX,"output_tokens":1}});
        assert_eq!(parse_provider_reply(Wire::Anthropic, &overflow).1, u64::MAX);
        assert_eq!(parse_provider_reply(Wire::Gemini, &serde_json::Value::Null), (String::new(), 0));
    }

    #[test]
    fn provider_completion_limits_and_explicit_skips_are_distinct() {
        assert!(provider_reply_is_truncated(Wire::Anthropic, &serde_json::json!({"stop_reason":"max_tokens"})));
        assert!(provider_reply_is_truncated(Wire::Gemini, &serde_json::json!({"candidates":[{"finishReason":"MAX_TOKENS"}]})));
        assert!(provider_reply_is_truncated(Wire::OpenAiCompat, &serde_json::json!({"choices":[{"finish_reason":"length"}]})));
        assert!(!provider_reply_is_truncated(Wire::OpenAiCompat, &serde_json::json!({"choices":[{"finish_reason":"stop"}]})));
        assert!(!provider_reply_is_truncated(Wire::Anthropic, &serde_json::Value::Null));
        assert!(explicit_skip(" \nSKIP_OPEN_CONJECTURE\n"));
        assert!(explicit_skip("<think>internal</think>SKIP_OPEN_CONJECTURE"));
        assert!(!explicit_skip(""));
        assert!(!explicit_skip("An error occurred"));
        assert!(!explicit_skip("```lean\n-- SKIP_OPEN_CONJECTURE\ntheorem main : True := by trivial\n```"));
    }

    #[test]
    fn route_debug_never_contains_header_values_or_endpoint() {
        let mut route = resolve_route("google", "gemini-2.5-flash", None, "test-credential-not-for-logs", AuthMethod::ApiKey).unwrap();
        route.endpoint.push_str("?sensitive=not-for-logs");
        let debug = format!("{route:?}");
        assert!(!debug.contains("test-credential"));
        assert!(!debug.contains("not-for-logs"));
        assert!(debug.contains("[redacted]"));
    }

    fn loopback_response(response: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("local test listener");
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "local client did not connect");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("local accept failed: {error}"),
                }
            };
            // Accepted sockets can inherit nonblocking mode on macOS.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                if stream.read(&mut byte).unwrap_or(0) == 0 { break; }
                request.push(byte[0]);
            }
            // Oversized responses deliberately cause the client to disconnect.
            let _ = stream.write_all(&response);
            // Half-close, then drain until the client releases the connection.
            // Dropping a socket with queued output can truncate large fixtures.
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut drain = [0; 1024];
            while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
        });
        (format!("http://{address}"), handle)
    }

    #[tokio::test]
    async fn provider_response_limits_and_json_errors_are_bounded() {
        // Explicitly disable all environment/system proxies: these fixtures must
        // never leave loopback, regardless of the developer's proxy settings.
        let client = provider_client_builder().no_proxy().build().unwrap();
        for (payload, expected) in [
            (b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_vec(), None),
            (b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnot-json".to_vec(), Some("Provider returned invalid JSON")),
            (format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", MAX_PROVIDER_BODY_BYTES + 1).into_bytes(), Some("Provider response exceeds 2 MiB limit")),
        ] {
            let (url, server) = loopback_response(payload);
            let result = provider_json(client.get(url).send().await.unwrap()).await;
            server.join().unwrap();
            match expected {
                None => assert_eq!(result.unwrap(), serde_json::json!({})),
                Some(error) => assert_eq!(result.unwrap_err(), error),
            }
        }
        let mut payload = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for _ in 0..=MAX_PROVIDER_BODY_BYTES / 8192 {
            payload.extend_from_slice(b"2000\r\n");
            payload.resize(payload.len() + 8192, b' ');
            payload.extend_from_slice(b"\r\n");
        }
        payload.extend_from_slice(b"0\r\n\r\n");
        let (url, server) = loopback_response(payload);
        let response = client.get(url).send().await.unwrap();
        assert_eq!(response.content_length(), None);
        assert_eq!(provider_json(response).await.unwrap_err(), "Provider response exceeds 2 MiB limit");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn bounded_intake_body_preserves_exact_bytes_at_limit() {
        let client = provider_client_builder().no_proxy().build().unwrap();
        for (body, limit) in [(b"".as_slice(), 0), (b"12345678".as_slice(), 8), (b"123456789".as_slice(), 8)] {
            for chunked in [false, true] {
                let mut payload = if chunked {
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec()
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes()
                };
                if chunked {
                    for chunk in body.chunks(3) {
                        payload.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                        payload.extend_from_slice(chunk);
                        payload.extend_from_slice(b"\r\n");
                    }
                    payload.extend_from_slice(b"0\r\n\r\n");
                } else {
                    payload.extend_from_slice(body);
                }
                let (url, server) = loopback_response(payload);
                let result = bounded_body(client.get(url).send().await.unwrap(), limit).await;
                server.join().unwrap();
                if body.len() > limit {
                    assert!(matches!(result, Err(BodyReadError::TooLarge)));
                } else {
                    assert_eq!(result.ok().expect("within limit"), body);
                }
            }
        }
        let (url, server) = loopback_response(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nshort".to_vec());
        assert!(matches!(bounded_body(client.get(url).send().await.unwrap(), 8).await, Err(BodyReadError::Transport(_))));
        server.join().unwrap();
    }

    fn free_account_fixture() -> crate::accounts::Account {
        serde_json::from_value(serde_json::json!({
            "id":"fixture", "provider_id":"openrouter", "provider_name":"untrusted display label",
            "label":"fixture", "auth_method":"api_key", "model":"openrouter/free",
            "model_label":null, "base_url":null, "enabled":true, "cooldown_until_ms":0,
            "drafted_count":0, "verified_count":0, "tokens_used":0, "created_at_ms":0,
        }))
        .unwrap()
    }

    #[test]
    fn free_route_rejects_overrides_paid_models_and_injection() {
        let mut account = free_account_fixture();
        for model in [
            "openrouter/free",
            "qwen/qwen3-4b:free",
            "deepseek/deepseek-r1-0528:free",
        ] {
            account.model = model.into();
            assert!(free_eligible(&account));
            let route = free_route(&account, "synthetic-fixture-key").unwrap();
            assert_eq!(route.endpoint, FREE_OPENROUTER_ENDPOINT);
            assert_eq!(route.model, model);
            assert_eq!(route.provider_name, "OpenRouter");
            assert_eq!(route.wire, Wire::OpenAiCompat);
        }
        for model in [
            "",
            "openrouter/auto",
            "openrouter/free ",
            " openrouter/free",
            "OPENROUTER/FREE",
            "qwen/qwen3",
            "qwen/qwen3:free:paid",
            "qwen/qwen3:free\n",
            "qwen/qwen3:free?model=paid",
            "qwen/qwen3:free#paid",
            "qwen/qwen3:FREE",
            "qwen//qwen3:free",
            "/qwen3:free",
            "qwen/:free",
            "../qwen3:free",
            "qwen/..:free",
            "qwen/qwen3%3Afree",
            "qwen/模型:free",
            "qwen/qwen3\",\"models\":[\"paid:free",
        ] {
            account.model = model.into();
            assert!(!free_eligible(&account), "model accepted: {model:?}");
            assert!(free_route(&account, "fixture").is_err());
        }
        account = free_account_fixture();
        for base in [
            "",
            "https://openrouter.ai/api/v1",
            FREE_OPENROUTER_ENDPOINT,
            "https://openrouter.ai.evil.invalid/api/v1",
        ] {
            account.base_url = Some(base.into());
            assert!(!free_eligible(&account));
        }
        account = free_account_fixture();
        for auth in [AuthMethod::OAuthPkce, AuthMethod::CompanionSession] {
            account.auth_method = auth;
            assert!(!free_eligible(&account));
        }
        account = free_account_fixture();
        account.provider_id = "OpenRouter".into();
        assert!(!free_eligible(&account));
        account = free_account_fixture();
        for credential in [
            "",
            " padded",
            "padded ",
            "two tokens",
            "bad\r\nX-Injection: yes",
            "bad\0key",
            "非ASCII",
        ] {
            assert!(free_route(&account, credential).is_err());
        }
    }

    #[tokio::test]
    async fn free_smoke_rejects_ineligible_accounts_before_transport() {
        let mut account = free_account_fixture();
        account.model = "paid/model".into();
        assert!(run_free_smoke(&account, "fixture").await.is_err());
        account = free_account_fixture();
        assert!(run_free_smoke(&account, "bad\r\nheader").await.is_err());
    }

    #[test]
    fn free_requests_never_include_paid_fallbacks() {
        let account = free_account_fixture();
        let route = free_route(&account, "synthetic-fixture-key").unwrap();
        let mut body = serde_json::json!({"model":"paid/model","models":["paid/fallback"],"route":"fallback","plugins":[{"id":"web"}],"provider":{"allow_fallbacks":true,"max_price":{"prompt":100,"completion":100}}});
        enforce_free_request(&route, &mut body);
        assert_eq!(body["model"], "openrouter/free");
        assert_eq!(body["provider"]["allow_fallbacks"], false);
        assert_eq!(
            body["provider"]["max_price"],
            serde_json::json!({"prompt":0,"completion":0,"request":0})
        );
        for field in ["models", "route", "plugins"] {
            assert!(body.get(field).is_none());
        }
        let smoke = smoke_request_body(&route);
        assert_eq!(smoke["provider"], body["provider"]);
        assert_eq!(smoke["max_tokens"], SMOKE_OUTPUT_TOKENS);
        assert!(provider_rate_limited(&route, 402));
        assert!(provider_rate_limited(&route, 429));
        assert!(provider_rate_limited(&route, 403));
        let mut paid = route.clone();
        paid.model = "paid/model".into();
        assert!(!provider_rate_limited(&paid, 402));
        assert!(!provider_rate_limited(&paid, 403));
        let original = serde_json::json!({"model":"paid/model"});
        let mut unchanged = original.clone();
        enforce_free_request(&paid, &mut unchanged);
        assert_eq!(unchanged, original);
    }

    #[tokio::test]
    async fn smoke_is_opt_in_and_uses_bounded_provider_requests() {
        let client = provider_client_builder().no_proxy().build().unwrap();
        for (provider, wire, response) in [
            (
                "anthropic",
                Wire::Anthropic,
                serde_json::json!({"content":[{"type":"text","text":"OK"}],"usage":{"output_tokens":1}}),
            ),
            (
                "google",
                Wire::Gemini,
                serde_json::json!({"candidates":[{"content":{"parts":[{"text":"OK"}]}}],"usageMetadata":{"totalTokenCount":1}}),
            ),
            (
                "openai",
                Wire::OpenAiCompat,
                serde_json::json!({"choices":[{"message":{"content":"OK"}}],"usage":{"total_tokens":1}}),
            ),
            (
                "openrouter",
                Wire::OpenAiCompat,
                serde_json::json!({"choices":[{"message":{"content":"OK"}}],"usage":{"total_tokens":1}}),
            ),
            (
                "bridge",
                Wire::AntigravityBridge,
                serde_json::json!({"choices":[{"message":{"content":"OK"}}],"usage":{"total_tokens":1}}),
            ),
        ] {
            let json = response.to_string();
            let (endpoint, server) = loopback_response(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                )
                .into_bytes(),
            );
            let route = LlmRoute {
                provider_id: provider.into(),
                provider_name: provider.into(),
                wire,
                endpoint,
                model: "fixture".into(),
                headers: vec![],
            };
            let body = smoke_request_body(&route);
            let limit = match wire {
                Wire::Anthropic => &body["max_tokens"],
                Wire::Gemini => &body["generationConfig"]["maxOutputTokens"],
                _ if provider == "openai" => &body["max_completion_tokens"],
                _ => &body["max_tokens"],
            };
            assert_eq!(limit.as_u64(), Some(SMOKE_OUTPUT_TOKENS as u64));
            // A denied call must leave the sole fixture response unconsumed.
            assert!(smoke_with_client(&route, false, &client).await.is_err());
            let result = smoke_with_client(&route, true, &client).await.unwrap();
            assert!(result.answered_ok);
            assert_eq!(result.tokens_used, 1);
            server.join().unwrap();
        }
    }

    #[tokio::test]
    async fn provider_transport_does_not_follow_redirects() {
        let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        destination.set_nonblocking(true).unwrap();
        let response = format!("HTTP/1.1 302 Found\r\nLocation: http://{}/redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", destination.local_addr().unwrap());
        let (url, server) = loopback_response(response.into_bytes());
        let client = provider_client_builder().no_proxy().build().unwrap();
        let response = client.get(url).header("x-api-key", "local-fixture-only").send().await.unwrap();
        assert_eq!(response.status().as_u16(), 302);
        assert_eq!(destination.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "explicit offline parser microbenchmark"]
    fn reply_extraction_benchmark() {
        let proof = format!("```lean\n{}theorem main : True := by trivial\n```", "-- ordinary proof comment\n".repeat(400));
        let reasoning = format!("{}{proof}", "<think>reasoning that is not part of the submitted proof</think>".repeat(256));
        for (name, raw) in [("plain", proof), ("thinking", reasoning)] {
            for (version, parse) in [("reference", reference_extract as fn(&str) -> Option<String>), ("current", extract_lean_code)] {
                let start = std::time::Instant::now();
                for _ in 0..200 { std::hint::black_box(parse(std::hint::black_box(&raw))); }
                println!("reply_extract {name} {version} ms={:.3}", start.elapsed().as_secs_f64() * 1000.);
            }
        }
    }

    #[test]
    fn extract_lean_code_enforces_guardrails() {
        assert_eq!(extract_lean_code("SKIP_OPEN_CONJECTURE"), None);
        assert_eq!(extract_lean_code("```lean\ntheorem main : True := by sorry\n```"), None);
        assert_eq!(extract_lean_code("```lean\ntheorem main : True := by trivial\n```").as_deref(), Some("theorem main : True := by trivial"));
        let think = "<think>\n```lean\ntheorem main : True := by sorry\n```\ninternal chain of thought\n</think>\n```lean\ntheorem main : True := by trivial\n```";
        assert_eq!(extract_lean_code(think).as_deref(), Some("theorem main : True := by trivial"));
        assert_eq!(extract_lean_code("theorem main : True := by\n  native_decide"), None);
        assert_eq!(extract_lean_code("axiom cheat : False\ntheorem main : True := by trivial"), None);
        assert_eq!(extract_lean_code("#eval 1 + 1\ntheorem main : True := by trivial"), None);
        // unfenced plain proof is accepted
        assert_eq!(extract_lean_code("theorem main : True := by trivial").as_deref(), Some("theorem main : True := by trivial"));
    }

    #[test]
    fn has_sorry_before_main_matches_mobile_vectors() {
        assert!(has_sorry_before_main("def bad := sorry\ntheorem main : True := by sorry"));
        assert!(!has_sorry_before_main("theorem main : True := by sorry"));
    }

    #[test]
    fn prompts_carry_feedback_for_repairs() {
        let p = ProblemCandidate { id: "mo-x".into(), liquid_points: 46.0, statement: "theorem main : True := by sorry".into(), code_lines: 1 };
        let fresh = build_prover_user_prompt(&p, None);
        assert!(fresh.contains("Problem ID: mo-x (46 liquid pts)"));
        assert!(fresh.contains("SKIP_OPEN_CONJECTURE"));
        let repair = RepairContext { attempt_number: 2, previous_lean_code: "theorem main : True := by\n  exact Nat.succ_eq_add_one".into(), compiler_feedback: "error: unknown identifier".into() };
        let rp = build_prover_user_prompt(&p, Some(&repair));
        assert!(rp.contains("Lean 4.33.1 Repair Attempt 2"));
        assert!(rp.contains("Exact Lean 4.33.1 Compiler Error Output"));
        assert!(rp.contains("error: unknown identifier"));
    }

    #[test]
    fn google_oauth_uses_bearer_and_never_puts_keys_in_urls() {
        let r = resolve_route("google", "gemini-2.5-pro", None, "ya29.google-oauth-access-token", AuthMethod::OAuthPkce).unwrap();
        assert_eq!(r.wire, Wire::Gemini);
        assert_eq!(r.endpoint, "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent");
        assert!(!r.endpoint.contains("key="));
        assert_eq!(header(&r, "authorization"), "Bearer ya29.google-oauth-access-token");
        assert_eq!(header(&r, "x-goog-api-key"), "");
    }

    #[test]
    fn google_api_key_uses_x_goog_api_key_header() {
        let r = resolve_route("google", "gemini-2.5-flash", None, "AIzaSyGeminiStudioKeyExample", AuthMethod::ApiKey).unwrap();
        assert_eq!(r.endpoint, "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent");
        assert_eq!(header(&r, "x-goog-api-key"), "AIzaSyGeminiStudioKeyExample");
        assert_eq!(header(&r, "authorization"), "");
    }

    #[test]
    fn openai_compat_hosts_get_bearer_and_chat_completions() {
        for (pid, model, endpoint) in [
            ("deepseek", "deepseek-reasoner", "https://api.deepseek.com/v1/chat/completions"),
            ("kimi", "kimi-k2-thinking", "https://api.moonshot.ai/v1/chat/completions"),
            ("muse", "muse-math-reasoner", "https://api.muse.ai/v1/chat/completions"),
            ("grok", "grok-4", "https://api.x.ai/v1/chat/completions"),
            ("openai", "gpt-4.1", "https://api.openai.com/v1/chat/completions"),
            ("deepinfra", "deepseek-ai/DeepSeek-R1-0528", "https://api.deepinfra.com/v1/openai/chat/completions"),
            ("huggingface", "deepseek-ai/DeepSeek-R1-0528", "https://router.huggingface.co/v1/chat/completions"),
        ] {
            let r = resolve_route(pid, model, None, "k-test-key", AuthMethod::ApiKey).unwrap();
            assert_eq!(r.wire, Wire::OpenAiCompat, "{pid}");
            assert_eq!(r.endpoint, endpoint, "{pid}");
            assert_eq!(header(&r, "authorization"), "Bearer k-test-key", "{pid}");
        }
    }

    #[test]
    fn openrouter_gets_attribution_headers() {
        let r = resolve_route("openrouter", "anthropic/claude-opus-5.6", None, "sk-or-test", AuthMethod::ApiKey).unwrap();
        assert_eq!(r.endpoint, "https://openrouter.ai/api/v1/chat/completions");
        assert_eq!(header(&r, "http-referer"), "https://github.com/faddat/leftafewthingsout");
        assert!(header(&r, "x-title").contains("LeftAFewThingsOut"));
    }

    #[test]
    fn anthropic_uses_x_api_key_and_version_header() {
        let r = resolve_route("anthropic", "claude-opus-5.6", None, "sk-ant-test", AuthMethod::ApiKey).unwrap();
        assert_eq!(r.wire, Wire::Anthropic);
        assert_eq!(r.endpoint, "https://api.anthropic.com/v1/messages");
        assert_eq!(header(&r, "x-api-key"), "sk-ant-test");
        assert_eq!(header(&r, "anthropic-version"), "2023-06-01");
        assert_eq!(header(&r, "authorization"), "");
    }

    #[test]
    fn azure_needs_a_base_url_and_uses_api_key_header() {
        assert!(resolve_route("azure", "gpt-4.1", None, "k", AuthMethod::ApiKey).is_err());
        let r = resolve_route("azure", "gpt-4.1", Some("https://myres.services.ai.azure.com/openai/v1/"), "azure-key", AuthMethod::ApiKey).unwrap();
        assert_eq!(r.endpoint, "https://myres.services.ai.azure.com/openai/v1/chat/completions");
        assert_eq!(header(&r, "api-key"), "azure-key");
        assert_eq!(header(&r, "authorization"), "");
    }

    #[test]
    fn antigravity_bearers_and_model_aliases_route_to_gemini() {
        let r = resolve_route("antigravity", "gemini-neon-medium", None, "ya29.abc", AuthMethod::OAuthPkce).unwrap();
        assert_eq!(r.wire, Wire::Gemini);
        assert_eq!(r.model, "gemini-2.5-pro");
        assert_eq!(r.endpoint, "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent");
        let r = resolve_route("antigravity", "gemini-carbon-medium", None, "ya29.abc", AuthMethod::OAuthPkce).unwrap();
        assert_eq!(r.model, "gemini-2.5-flash");
    }

    #[test]
    fn every_catalog_route_resolves() {
        let catalog = crate::catalog::catalog();
        let mut n = 0;
        let mut placeholders = 0;
        for m in catalog["models"].as_array().unwrap() {
            for r in m["routes"].as_array().unwrap() {
                let pid = r["providerId"].as_str().unwrap();
                // Placeholder routes carry no model id (unknown mapping or enterprise template).
                let Some(mid) = r["apiModelId"].as_str() else {
                    placeholders += 1;
                    continue;
                };
                let res = resolve_route(pid, mid, None, "test-credential", AuthMethod::ApiKey);
                // template providers legitimately require a base URL; everything else must resolve
                if res.is_err() {
                    let base = catalog["providers"][pid]["baseUrl"].as_str().unwrap_or("");
                    assert!(base.is_empty(), "{pid}/{mid}: {res:?}");
                } else {
                    let route = res.unwrap();
                    assert!(route.endpoint.starts_with("https://") || route.endpoint.starts_with("http://"), "{pid}/{mid}: {}", route.endpoint);
                    n += 1;
                }
            }
        }
        assert!(n >= 340, "only {n} catalog routes resolved ({placeholders} placeholders)");
    }

    #[test]
    fn free_pricing_validation_accepts_zero_and_rejects_nonzero_or_missing() {
        let payload = serde_json::json!({
            "data": [
                {"id": "qwen/qwen3-4b:free", "pricing": {"prompt": "0", "completion": "0"}},
                {"id": "deepseek/deepseek-r1:free", "pricing": {"prompt": "0.0", "completion": "0.00", "request": "0"}},
                {"id": "meta/llama-3:free", "pricing": {"prompt": 0, "completion": 0, "request": null}},
                {"id": "vendor/paid-prompt:free", "pricing": {"prompt": "0.000001", "completion": "0"}},
                {"id": "vendor/paid-completion:free", "pricing": {"prompt": "0", "completion": "0.000002"}},
                {"id": "vendor/paid-request:free", "pricing": {"prompt": "0", "completion": "0", "request": "0.01"}},
                {"id": "vendor/dynamic-sentinel:free", "pricing": {"prompt": "-1", "completion": "-1"}},
                {"id": "vendor/tiny-nonzero:free", "pricing": {"prompt": "0.0000000000000000000000000000000000001", "completion": "0"}},
                {"id": "vendor/missing-pricing:free"},
                {"id": "vendor/missing-completion:free", "pricing": {"prompt": "0"}},
                {"id": "paid/model", "pricing": {"prompt": "0", "completion": "0"}}
            ]
        });
        let catalog = parse_openrouter_models_pricing(&payload).unwrap();

        for free_id in [
            "qwen/qwen3-4b:free",
            "deepseek/deepseek-r1:free",
            "meta/llama-3:free",
            // Meta-router alias absent from `data` still passes (backed by max_price: 0).
            "openrouter/free",
        ] {
            assert_eq!(
                validate_model_against_catalog(
                    free_id,
                    &catalog,
                    FreeVerificationOutcome::VerifiedLive,
                ),
                Ok(FreeVerificationOutcome::VerifiedLive),
                "expected free model `{free_id}` to pass",
            );
        }

        for rejected_id in [
            "vendor/paid-prompt:free",
            "vendor/paid-completion:free",
            "vendor/paid-request:free",
            "vendor/dynamic-sentinel:free",
            "vendor/tiny-nonzero:free",
            "vendor/missing-pricing:free",
            "vendor/missing-completion:free",
            "vendor/not-in-catalog:free",
            "paid/model",
            "openrouter/auto",
        ] {
            assert!(
                validate_model_against_catalog(
                    rejected_id,
                    &catalog,
                    FreeVerificationOutcome::VerifiedLive,
                )
                .is_err(),
                "expected model `{rejected_id}` to be rejected",
            );
        }

        // If openrouter/free IS present in the catalog with non-zero pricing, reject it.
        let paid_router = serde_json::json!({
            "data": [
                {"id": "openrouter/free", "pricing": {"prompt": "0.0001", "completion": "0"}}
            ]
        });
        let paid_router_catalog = parse_openrouter_models_pricing(&paid_router).unwrap();
        assert!(validate_model_against_catalog(
            "openrouter/free",
            &paid_router_catalog,
            FreeVerificationOutcome::VerifiedLive,
        )
        .is_err());

        // Empty or malformed catalog payloads fail parsing cleanly.
        assert!(parse_openrouter_models_pricing(&serde_json::json!({"data": []})).is_err());
        assert!(parse_openrouter_models_pricing(&serde_json::json!({})).is_err());
    }

    #[tokio::test]
    async fn free_pricing_ttl_cache_hits_then_expires_and_revalidates() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = FreePricingCache::new(FREE_PRICING_CACHE_TTL);
        let fetches = AtomicUsize::new(0);
        let t0 = Instant::now();

        let initial_payload = serde_json::json!({
            "data": [
                {"id": "qwen/qwen3-4b:free", "pricing": {"prompt": "0", "completion": "0"}},
                {"id": "vendor/paid:free", "pricing": {"prompt": "0.000001", "completion": "0"}}
            ]
        });
        let updated_payload = serde_json::json!({
            "data": [
                {"id": "qwen/qwen3-4b:free", "pricing": {"prompt": "0.000002", "completion": "0.000006"}},
                {"id": "vendor/paid:free", "pricing": {"prompt": "0", "completion": "0"}}
            ]
        });

        // Cold cache: live fetch succeeds and caches pricing.
        let first = verify_free_model_with_fetcher("qwen/qwen3-4b:free", &cache, t0, || async {
            fetches.fetch_add(1, Ordering::SeqCst);
            parse_openrouter_models_pricing(&initial_payload)
        })
        .await;
        assert_eq!(first, Ok(FreeVerificationOutcome::VerifiedLive));
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Within TTL (14m < 15m): cache hit, zero extra fetches.
        let t_hit = t0 + Duration::from_secs(14 * 60);
        let second = verify_free_model_with_fetcher("qwen/qwen3-4b:free", &cache, t_hit, || async {
            fetches.fetch_add(1, Ordering::SeqCst);
            Err("fetcher must not be called on cache hit".into())
        })
        .await;
        assert_eq!(second, Ok(FreeVerificationOutcome::VerifiedCached));
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Paid model in the same cached catalog is rejected without re-fetching.
        let cached_paid = verify_free_model_with_fetcher("vendor/paid:free", &cache, t_hit, || async {
            fetches.fetch_add(1, Ordering::SeqCst);
            Err("fetcher must not be called on cache hit".into())
        })
        .await;
        assert!(cached_paid.is_err());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // At TTL boundary (15m): cache expired, refetches and catches price flip to paid.
        let t_expired = t0 + FREE_PRICING_CACHE_TTL;
        let after_expiry =
            verify_free_model_with_fetcher("qwen/qwen3-4b:free", &cache, t_expired, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                parse_openrouter_models_pricing(&updated_payload)
            })
            .await;
        let err = after_expiry.unwrap_err();
        assert!(err.contains("non-zero"), "unexpected error: {err}");
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        // Refreshed catalog is now cached for the next 15m window.
        let t_post_refresh = t_expired + Duration::from_secs(60);
        let now_free =
            verify_free_model_with_fetcher("vendor/paid:free", &cache, t_post_refresh, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Err("fetcher must not be called after refresh".into())
            })
            .await;
        assert_eq!(now_free, Ok(FreeVerificationOutcome::VerifiedCached));
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn free_pricing_offline_fallback_respects_static_free_model_rules() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = FreePricingCache::new(FREE_PRICING_CACHE_TTL);
        let now = Instant::now();
        let fetches = AtomicUsize::new(0);

        for model in ["openrouter/free", "qwen/qwen3-4b:free"] {
            let outcome = verify_free_model_with_fetcher(model, &cache, now, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Err("offline".into())
            })
            .await;
            assert_eq!(outcome, Ok(FreeVerificationOutcome::OfflineFallback));
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        // Non-free model IDs are rejected immediately without even calling the fetcher.
        for model in ["openai/gpt-4o", "openrouter/auto", "qwen/qwen3:FREE"] {
            let outcome = verify_free_model_with_fetcher(model, &cache, now, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(HashMap::new())
            })
            .await;
            assert!(outcome.is_err());
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn free_pricing_live_http_guard_blocks_paid_and_allows_free_attempts() {
        let client = provider_client_builder().no_proxy().build().unwrap();
        let problem = ProblemCandidate {
            id: "mo-free-guard".into(),
            liquid_points: 10.0,
            statement: "theorem main : True := by sorry".into(),
            code_lines: 1,
        };

        // 1) Paid pricing payload blocks request before touching completions endpoint.
        let paid_models_body = serde_json::json!({
            "data": [
                {"id": "qwen/qwen3-4b:free", "pricing": {"prompt": "0.000005", "completion": "0"}}
            ]
        })
        .to_string();
        let (models_url, models_server) = loopback_response(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{paid_models_body}",
                paid_models_body.len()
            )
            .into_bytes(),
        );
        let unused_completions = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        unused_completions.set_nonblocking(true).unwrap();
        let paid_route = LlmRoute {
            provider_id: "openrouter".into(),
            provider_name: "OpenRouter".into(),
            wire: Wire::OpenAiCompat,
            model: "qwen/qwen3-4b:free".into(),
            endpoint: format!("http://{}", unused_completions.local_addr().unwrap()),
            headers: vec![("content-type".into(), "application/json".into())],
        };
        let paid_cache = FreePricingCache::new(FREE_PRICING_CACHE_TTL);
        let paid_res = run_llm_attempt_with_client(
            &paid_route,
            &problem,
            None,
            &client,
            Some((&paid_cache, &models_url)),
        )
        .await;
        models_server.join().unwrap();
        assert_eq!(paid_res.status, AttemptStatus::Error);
        assert!(paid_res.summary.contains("non-zero"), "summary: {}", paid_res.summary);
        assert_eq!(
            unused_completions.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        // 2) Zero pricing payload allows attempt and caches result across a second call.
        let free_models_body = serde_json::json!({
            "data": [
                {"id": "qwen/qwen3-4b:free", "pricing": {"prompt": "0", "completion": "0"}}
            ]
        })
        .to_string();
        let (free_models_url, free_models_server) = loopback_response(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{free_models_body}",
                free_models_body.len()
            )
            .into_bytes(),
        );
        let completion_body = serde_json::json!({
            "choices": [{"message": {"content": "```lean\ntheorem main : True := by trivial\n```"}}],
            "usage": {"total_tokens": 12}
        })
        .to_string();
        let (comp_url, comp_server) = loopback_response(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{completion_body}",
                completion_body.len()
            )
            .into_bytes(),
        );
        let free_cache = FreePricingCache::new(FREE_PRICING_CACHE_TTL);
        let ok_route = LlmRoute {
            provider_id: "openrouter".into(),
            provider_name: "OpenRouter".into(),
            wire: Wire::OpenAiCompat,
            model: "qwen/qwen3-4b:free".into(),
            endpoint: comp_url,
            headers: vec![("content-type".into(), "application/json".into())],
        };
        let ok_res = run_llm_attempt_with_client(
            &ok_route,
            &problem,
            None,
            &client,
            Some((&free_cache, &free_models_url)),
        )
        .await;
        free_models_server.join().unwrap();
        comp_server.join().unwrap();
        assert_eq!(ok_res.status, AttemptStatus::Drafted);
        assert_eq!(
            ok_res.lean_proof.as_deref(),
            Some("theorem main : True := by trivial")
        );
        assert_eq!(ok_res.tokens_used, 12);
    }

    fn header(r: &LlmRoute, name: &str) -> String {
        r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or_default()
    }
}
