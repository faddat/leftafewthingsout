//! Builds `src/data/hf_repos.json`: Artificial Analysis model slug → Hugging Face repo id.
//!
//! Open-weight models publish their weights on Hugging Face, and the HF Inference Router
//! (`https://router.huggingface.co/v1/chat/completions`) serves any public repo by id. The
//! Artificial Analysis model page lists the repo in its "Model weights" row, so every
//! open-weight leaderboard model gets a callable route even when it is not on OpenRouter.
//!
//! Usage (from `lts_harness/tauri`):
//!   cargo run -p leftafewthingsout-app --bin aa_hf_repos                 # refresh (network)
//!   cargo run -p leftafewthingsout-app --bin aa_hf_repos -- --check      # offline: verify the file parses
//!
//! Downloaded pages are untrusted input: only the repo id is extracted (strict charset) and
//! nothing from them is executed or written elsewhere.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

const LB_MODEL: &str = "https://artificialanalysis.ai/models";

fn build_regexes() -> Result<(regex::Regex, regex::Regex), String> {
    let weights = regex::Regex::new(
        r#"Model weights</span></th>.{0,600}?href="https://huggingface\.co/([A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*)""#,
    )
    .map_err(|e| format!("compile weights regex: {e}"))?;
    let first_link = regex::Regex::new(
        r#"href="https://huggingface\.co/([A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*)""#,
    )
    .map_err(|e| format!("compile first_link regex: {e}"))?;
    Ok((weights, first_link))
}

fn extract_hf_repo(html: &str, weights: &regex::Regex, first_link: &regex::Regex) -> Option<String> {
    weights
        .captures(html)
        .or_else(|| first_link.captures(html))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned())
}

struct LookupOutcome {
    slug: String,
    status: u16,
    repo: Option<String>,
    len: usize,
}

fn record_lookup(
    existing: &mut BTreeMap<String, String>,
    res: Result<Result<LookupOutcome, String>, tokio::task::JoinError>,
) {
    if let Ok(Ok(LookupOutcome { slug, status, repo, len })) = res {
        match repo {
            Some(r) => {
                println!("  {slug:<40} {r}");
                existing.insert(slug, r);
            }
            None => println!("  {slug:<40} no weights link (HTTP {status}, {len} bytes)"),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("aa_hf_repos: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let catalog_path = root.join("../src/data/aaCatalog.json");
    let out_path = root.join("../src/data/hf_repos.json");
    let check = std::env::args().any(|a| a == "--check");
    if check {
        let raw = std::fs::read_to_string(&out_path)
            .map_err(|e| format!("read {}: {e}", out_path.display()))?;
        let existing: BTreeMap<String, String> = serde_json::from_str(&raw)
            .map_err(|e| format!("parse {}: {e}", out_path.display()))?;
        println!("hf_repos.json ok: {} entries", existing.len());
        return Ok(());
    }
    let catalog_raw = std::fs::read_to_string(&catalog_path)
        .map_err(|e| format!("read {}: {e}", catalog_path.display()))?;
    let catalog: Value = serde_json::from_str(&catalog_raw)
        .map_err(|e| format!("parse {}: {e}", catalog_path.display()))?;
    let mut existing: BTreeMap<String, String> = std::fs::read_to_string(&out_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let client = reqwest::Client::builder()
        .user_agent(concat!("leftafewthingsout-tauri/", env!("CARGO_PKG_VERSION"), " (catalog builder)"))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("build reqwest client: {e}"))?;
    let (weights, first_link) = build_regexes()?;
    let weights = Arc::new(weights);
    let first_link = Arc::new(first_link);

    let mut todo: Vec<String> = Vec::new();
    for m in catalog["models"].as_array().into_iter().flatten() {
        let slug = m["slug"].as_str().unwrap_or("");
        if slug.is_empty() || m["isOpenWeights"].as_bool() != Some(true) || existing.contains_key(slug) {
            continue;
        }
        todo.push(slug.to_string());
    }
    println!("{} open-weight models to look up ({} already mapped)", todo.len(), existing.len());

    let mut set = tokio::task::JoinSet::new();
    for slug in todo {
        let client = client.clone();
        let weights = weights.clone();
        let first_link = first_link.clone();
        set.spawn(async move {
            let resp = client.get(format!("{LB_MODEL}/{slug}")).send().await.map_err(|e| e.to_string())?;
            let status = resp.status();
            let html = resp.text().await.map_err(|e| e.to_string())?;
            let repo = extract_hf_repo(&html, &weights, &first_link);
            Ok::<_, String>(LookupOutcome { slug, status: status.as_u16(), repo, len: html.len() })
        });
        while set.len() >= 6 {
            if let Some(res) = set.join_next().await {
                record_lookup(&mut existing, res);
            }
        }
    }
    while let Some(res) = set.join_next().await {
        record_lookup(&mut existing, res);
    }
    // Drop entries whose slug no longer exists in the catalog.
    let slugs: BTreeSet<String> = catalog["models"].as_array().into_iter().flatten().filter_map(|m| m["slug"].as_str().map(str::to_string)).collect();
    existing.retain(|slug, repo| slugs.contains(slug) && repo.contains('/'));
    let out = serde_json::to_string_pretty(&existing)
        .map_err(|e| format!("serialize hf_repos.json: {e}"))?;
    std::fs::write(&out_path, out)
        .map_err(|e| format!("write {}: {e}", out_path.display()))?;
    println!("wrote {} ({} models mapped to Hugging Face repos)", out_path.display(), existing.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regexes_prefer_model_weights_row_over_earlier_hf_link() {
        let (weights, first_link) = build_regexes().unwrap();
        let html = concat!(
            r#"<a href="https://huggingface.co/other/unrelated">blog</a>"#,
            r#"<th><span>Model weights</span></th><td><a href="https://huggingface.co/deepseek-ai/DeepSeek-V3">weights</a></td>"#,
        );
        assert_eq!(extract_hf_repo(html, &weights, &first_link).as_deref(), Some("deepseek-ai/DeepSeek-V3"));
    }

    #[test]
    fn extract_falls_back_to_first_link_or_none() {
        let (weights, first_link) = build_regexes().unwrap();
        let html = r#"<a href="https://huggingface.co/Qwen/Qwen3-32B">repo</a>"#;
        assert_eq!(extract_hf_repo(html, &weights, &first_link).as_deref(), Some("Qwen/Qwen3-32B"));
        assert_eq!(extract_hf_repo("<html>no links</html>", &weights, &first_link), None);
    }
}
