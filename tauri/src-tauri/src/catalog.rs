//! Artificial Analysis LLM-leaderboard catalog, embedded at compile time.
//!
//! `src/data/aaCatalog.json` is generated from https://artificialanalysis.ai/leaderboards/models
//! + the OpenRouter model index by `prover-rs`'s `build_aa_catalog`. `src/data/hf_repos.json`
//! (built by `cargo run -p leftafewthingsout-app --bin aa_hf_repos`) maps every open-weight
//! model to its Hugging Face repo, so those models are callable through the HF Inference Router
//! even when OpenRouter has no id for them. [`catalog`] merges both: every entry ends up with
//! concrete `routes[].{providerId, apiModelId}` that [`crate::llm::resolve_route`] turns into an
//! endpoint.

use std::sync::OnceLock;

use serde_json::Value;

const AA_CATALOG_JSON: &str = include_str!("../../src/data/aaCatalog.json");
const HF_REPOS_JSON: &str = include_str!("../../src/data/hf_repos.json");

static CATALOG: OnceLock<Value> = OnceLock::new();

pub fn catalog() -> Value {
    CATALOG.get_or_init(|| {
        let mut c: Value = serde_json::from_str(AA_CATALOG_JSON).expect("aaCatalog.json is valid JSON");
        let repos: std::collections::BTreeMap<String, String> = serde_json::from_str(HF_REPOS_JSON).expect("hf_repos.json is valid JSON");
        if let Some(models) = c["models"].as_array_mut() {
            for m in models.iter_mut() {
                let Some(repo) = m["slug"].as_str().and_then(|s| repos.get(s)) else { continue };
                let routes = m["routes"].as_array_mut().expect("routes array");
                let has_hf = routes.iter().any(|r| r["providerId"] == "huggingface" && r["apiModelId"].is_string());
                if !has_hf {
                    routes.push(serde_json::json!({"providerId": "huggingface", "apiModelId": repo, "idSource": "aa-model-weights"}));
                }
                let providers = m["apiProviders"].as_array_mut().expect("apiProviders array");
                if !providers.iter().any(|p| p == "Hugging Face") {
                    providers.push(serde_json::json!("Hugging Face"));
                }
            }
        }
        c
    })
    .clone()
}

/// Models with at least one concrete API route (a non-null `apiModelId`).
pub fn routable_models() -> Vec<Value> {
    models().into_iter().filter(|m| m["routes"].as_array().is_some_and(|r| r.iter().any(|r| r["apiModelId"].is_string()))).collect()
}

/// Number of distinct concrete (provider, model id) routes across the catalog.
pub fn route_count() -> usize {
    models().iter().filter_map(|m| m["routes"].as_array()).map(|r| r.iter().filter(|r| r["apiModelId"].is_string()).count()).sum()
}

pub fn model_count() -> usize {
    models().len()
}

/// Models sorted by Intelligence Index, best first.
pub fn models() -> Vec<Value> {
    let mut v = catalog()["models"].as_array().cloned().unwrap_or_default();
    v.sort_by(|a, b| b["intelligenceIndex"].as_f64().unwrap_or(0.0).total_cmp(&a["intelligenceIndex"].as_f64().unwrap_or(0.0)));
    v
}

#[allow(dead_code)]
pub fn find_model(slug: &str) -> Option<Value> {
    models().into_iter().find(|m| m["slug"].as_str() == Some(slug))
}

pub fn provider(provider_id: &str) -> Option<Value> {
    catalog()["providers"].get(provider_id).cloned()
}

pub fn provider_name(provider_id: &str) -> Option<String> {
    provider(provider_id).and_then(|p| p["name"].as_str().map(str::to_string))
}

/// Distinct creators in catalog order.
pub fn creators() -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    catalog()["models"].as_array().into_iter().flatten().for_each(|m| {
        if let Some(c) = m["creator"].as_str() {
            seen.insert(c.to_string());
        }
    });
    seen.into_iter().collect()
}

/// A model id is accepted when it is one of the provider's catalog routes, a legacy preset
/// model, or the provider is self-hosted / unknown (any id goes).
pub fn validate_model(provider_id: &str, model: &str) -> Result<(), String> {
    if model.trim().is_empty() {
        return Err("model is required".into());
    }
    if provider(provider_id).is_none() {
        return Ok(());
    }
    let on_route = catalog()["models"].as_array().into_iter().flatten().any(|m| {
        m["routes"].as_array().into_iter().flatten().any(|r| r["providerId"].as_str() == Some(provider_id) && r["apiModelId"].as_str() == Some(model))
    });
    if on_route {
        return Ok(());
    }
    let legacy_ok = crate::llm::legacy_preset(provider_id).is_some_and(|p| {
        p.recommended_models.contains(&model) || p.recommended_models.iter().any(|r| model.starts_with(r)) || model.contains('/')
    });
    if legacy_ok || provider(provider_id).map(|p| p["kind"] == "local" || p["baseUrlTemplate"].as_str().is_some_and(|t| !t.is_empty())).unwrap_or(false) {
        return Ok(());
    }
    Err(format!("{model:?} is not a known {provider_id} model id; pick it from the catalog"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_well_formed_and_every_model_has_a_route() {
        let c = catalog();
        let models = c["models"].as_array().expect("models array");
        assert!(models.len() >= 200, "expected the full leaderboard, got {}", models.len());
        let providers = c["providers"].as_object().expect("providers object");
        assert!(providers.len() >= 50, "got {} providers", providers.len());
        let mut routed = 0;
        let mut open_weights = 0;
        for m in models {
            assert!(m["slug"].is_string() && m["creator"].is_string(), "{m}");
            let routes = m["routes"].as_array().cloned().unwrap_or_default();
            if routes.iter().any(|r| r["apiModelId"].is_string()) {
                routed += 1;
            }
            // Every open-weight model is callable through the Hugging Face Inference Router.
            if m["isOpenWeights"].as_bool() == Some(true) {
                open_weights += 1;
                assert!(routes.iter().any(|r| r["providerId"] == "huggingface" && r["apiModelId"].is_string()), "open-weight model without HF route: {}", m["slug"]);
            }
            for r in &routes {
                let pid = r["providerId"].as_str().unwrap_or_default();
                assert!(providers.contains_key(pid), "route to unknown provider {pid}");
                // Placeholder routes carry a null id (unknown mapping or enterprise template).
                assert!(r["apiModelId"].is_string() || r["apiModelId"].is_null(), "{r}");
            }
        }
        assert!(open_weights >= 150, "only {open_weights} open-weight models");
        assert!(routed >= 180, "only {routed} models have a concrete API route");
        assert!(route_count() >= 340, "only {} concrete routes", route_count());
    }

    #[test]
    fn lookups_and_model_validation() {
        assert_eq!(find_model("claude-opus-5-6").unwrap()["creator"], "Anthropic");
        assert!(models().len() >= 200);
        assert!(creators().len() >= 50);
        assert_eq!(provider_name("openai").as_deref(), Some("OpenAI"));
        assert!(validate_model("openai", "gpt-4.1").is_ok());
        assert!(validate_model("deepseek", "deepseek-reasoner").is_ok());
        assert!(validate_model("openrouter", "anything/goes").is_ok());
        assert!(validate_model("self-hosted-host", "whatever").is_ok());
        assert!(validate_model("anthropic", "not-a-model").is_err());
        assert!(validate_model("anthropic", "  ").is_err());
    }

    #[test]
    fn fee_recipient_and_handle_are_pinned() {
        assert_eq!(crate::fees::FEE_RECIPIENT_ACCOUNT, "faddat");
        assert_eq!(crate::fees::FEE_BPS, 1_000);
    }
}
