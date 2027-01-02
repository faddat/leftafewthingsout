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

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

const LB_MODEL: &str = "https://artificialanalysis.ai/models";

#[tokio::main]
async fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let catalog_path = root.join("../src/data/aaCatalog.json");
    let out_path = root.join("../src/data/hf_repos.json");
    let check = std::env::args().any(|a| a == "--check");
    if check {
        let existing: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(&out_path).expect("hf_repos.json")).expect("valid json");
        println!("hf_repos.json ok: {} entries", existing.len());
        return;
    }
    let catalog: Value = serde_json::from_str(&std::fs::read_to_string(&catalog_path).expect("aaCatalog.json")).expect("valid catalog");
    let mut existing: BTreeMap<String, String> = std::fs::read_to_string(&out_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();

    let client = reqwest::Client::builder()
        .user_agent(concat!("leftafewthingsout-tauri/", env!("CARGO_PKG_VERSION"), " (catalog builder)"))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("client");
    let weights = std::sync::Arc::new(regex::Regex::new(r#"Model weights</span></th>.{0,600}?href="https://huggingface\.co/([A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*)""#).expect("regex"));
    let first_link = std::sync::Arc::new(regex::Regex::new(r#"href="https://huggingface\.co/([A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*)""#).expect("regex"));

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
            let repo = weights.captures(&html).or_else(|| first_link.captures(&html)).map(|c| c[1].to_string());
            Ok::<_, String>((slug, status.as_u16(), repo, html.len()))
        });
        while set.len() >= 6 {
            if let Some(Ok(Ok((slug, status, repo, len)))) = set.join_next().await {
                match repo {
                    Some(r) => {
                        println!("  {slug:<40} {r}");
                        existing.insert(slug, r);
                    }
                    None => println!("  {slug:<40} no weights link (HTTP {status}, {len} bytes)"),
                }
            }
        }
    }
    while let Some(res) = set.join_next().await {
        if let Ok(Ok((slug, status, repo, len))) = res {
            match repo {
                Some(r) => {
                    println!("  {slug:<40} {r}");
                    existing.insert(slug, r);
                }
                None => println!("  {slug:<40} no weights link (HTTP {status}, {len} bytes)"),
            }
        }
    }
    // Drop entries whose slug no longer exists in the catalog.
    let slugs: std::collections::BTreeSet<String> = catalog["models"].as_array().into_iter().flatten().filter_map(|m| m["slug"].as_str().map(str::to_string)).collect();
    existing.retain(|slug, repo| slugs.contains(slug) && repo.contains('/'));
    let out = serde_json::to_string_pretty(&existing).expect("serialize");
    std::fs::write(&out_path, out).expect("write hf_repos.json");
    println!("wrote {} ({} models mapped to Hugging Face repos)", out_path.display(), existing.len());
}
