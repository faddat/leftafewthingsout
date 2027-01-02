//! Build the Artificial Analysis/OpenRouter catalog as JSON. Never changes harness configs.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{Context, Result};
use clap::Parser;
use regex::Regex;
use serde_json::{json, Value as V};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

static HTML_ENTITY_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"&#(x[0-9a-fA-F]+|[0-9]+);").ok());
static WHITESPACE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+").ok());
static HTML_TAG_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"<[^>]+>").ok());
static NEXT_CHUNK_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?s)self\.__next_f\.push\(\[1,"((?:[^"\\]|\\.)*)"\]\)"#).ok());
static MODEL_START_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"\{"id":"[0-9a-f-]{36}","release":\{"slug""#).ok());
static TR_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?s)<tr[^>]*>(.*?)</tr>").ok());
static CELL_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?s)<t[dh][^>]*>(.*?)</t[dh]>").ok());
static IMG_ALT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"<img alt="([^"]*)""#).ok());
static MODEL_HREF_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"href="(/models/[^"]+)""#).ok());
static NON_ALNUM_DOT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[^a-z0-9.]+").ok());
static TRAILING_ZERO_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\.0+$").ok());
static PAREN_VARIANT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\s*\(.*\)\s*$").ok());
const LB: &str = "https://artificialanalysis.ai/leaderboards/models";
const OR: &str = "https://openrouter.ai/api/v1/models";
#[derive(Parser)]
#[command(
    about = "Build a JSON model catalog from public Artificial Analysis and OpenRouter indexes"
)]
struct Args {
    #[arg(long)]
    refresh: bool,
    #[arg(long)]
    providers: bool,
    #[arg(long)]
    offline: bool,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/.cache/aa"))]
    cache_dir: PathBuf,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/data/aa_api_providers.json"))]
    provider_definitions: PathBuf,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/generated/aaCatalog.json"))]
    output: PathBuf,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/generated/AA_CATALOG.md"))]
    report: PathBuf,
}
fn s<'a>(v: &'a V, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn score(v: &V) -> f64 {
    v["intelligenceIndex"]
        .as_f64()
        .filter(|x| *x != 0.)
        .unwrap_or(-1.)
}
fn cached(
    args: &Args,
    client: &reqwest::blocking::Client,
    name: &str,
    url: &str,
) -> Result<String> {
    let path = args.cache_dir.join(name);
    if args.offline || path.exists() && !args.refresh {
        return fs::read_to_string(&path).with_context(|| {
            format!(
                "{}: no readable cache for {name}",
                if args.offline { "offline" } else { "cache" }
            )
        });
    }
    fs::create_dir_all(&args.cache_dir)?;
    let text = client.get(url).send()?.error_for_status()?.text()?;
    fs::write(path, &text)?;
    Ok(text)
}
fn decode_html(s: &str) -> String {
    let mut out = s
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    if let Some(re) = HTML_ENTITY_RE.as_ref() {
        out = re
            .replace_all(&out, |c: &regex::Captures| {
                let value = if let Some(x) = c[1].strip_prefix('x') {
                    u32::from_str_radix(x, 16).ok()
                } else {
                    c[1].parse().ok()
                };
                value
                    .and_then(char::from_u32)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| c[0].into())
            })
            .into_owned();
    }
    out.replace("&amp;", "&")
}
fn text(html: &str) -> String {
    let no_tags = match HTML_TAG_RE.as_ref() {
        Some(re) => re.replace_all(html, " "),
        None => std::borrow::Cow::Borrowed(html),
    };
    let collapsed = match WHITESPACE_RE.as_ref() {
        Some(re) => re.replace_all(&no_tags, " "),
        None => no_tags,
    };
    decode_html(&collapsed).trim().into()
}
fn parse_leaderboard(html: &str) -> Vec<V> {
    let (Some(chunks), Some(starts)) = (NEXT_CHUNK_RE.as_ref(), MODEL_START_RE.as_ref()) else {
        return vec![];
    };
    let payload = chunks
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<String>(&format!("\"{}\"", &c[1])).ok())
        .collect::<String>();
    let mut models = vec![];
    for m in starts.find_iter(&payload) {
        let mut stream = serde_json::Deserializer::from_str(&payload[m.start()..]).into_iter::<V>();
        if let Some(Ok(v)) = stream.next() {
            models.push(v);
        }
    }
    models
}
fn parse_table(html: &str) -> Vec<V> {
    let (Some(row), Some(cells), Some(image), Some(href)) = (
        TR_RE.as_ref(),
        CELL_RE.as_ref(),
        IMG_ALT_RE.as_ref(),
        MODEL_HREF_RE.as_ref(),
    ) else {
        return vec![];
    };
    let mut models = vec![];
    for r in row.captures_iter(html) {
        let cs: Vec<_> = cells
            .captures_iter(&r[1])
            .map(|c| c[1].to_owned())
            .collect();
        if cs.len() < 7 {
            continue;
        }
        let mut first = cs[0].split("<span class=\"font-normal text-neutral-500\">");
        let name = text(first.next().unwrap_or(""));
        let level = first
            .next()
            .map(|x| text(x.split("</span>").next().unwrap_or("")))
            .unwrap_or_default();
        let Some(url) = href
            .captures_iter(&cs[6])
            .map(|c| c[1].to_owned())
            .find(|x| !x.ends_with("/providers"))
        else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let creator = image
            .captures(&cs[0])
            .map(|c| decode_html(&c[1]))
            .unwrap_or_default();
        models.push(json!({"release":{"slug":url.trim_start_matches("/models/"),"name":name},"name":name,"suffix":if level.is_empty(){V::Null}else{json!(level)},"modelCreatorName":creator,"isReasoning":!level.is_empty()&&!level.to_lowercase().contains("non-reasoning"),"isOpenWeights":false,"parameters":null,"intelligenceIndex":null,"contextWindowTokens":null,"price1mInputTokens":null,"price1mOutputTokens":null,"cacheHitPrice":null,"timeToFirstAnswerToken":null,"outputSpeed":null,"_from_table":true}));
    }
    models
}
fn prefix(creator: &str) -> &str {
    match creator {
        "OpenAI" => "openai",
        "Anthropic" => "anthropic",
        "Google" => "google",
        "SpaceX" | "xAI" => "x-ai",
        "Kimi" | "Moonshot AI" => "moonshotai",
        "DeepSeek" => "deepseek",
        "MiniMax" => "minimax",
        "Alibaba" | "Alibaba Cloud" => "qwen",
        "Z.ai" => "z-ai",
        "Mistral" => "mistralai",
        "StepFun" => "stepfun",
        "InclusionAI" => "inclusionai",
        "Baidu" => "baidu",
        "Tencent" => "tencent",
        "Upstage" => "upstage",
        "Cohere" => "cohere",
        "NVIDIA" => "nvidia",
        "Perplexity" => "perplexity",
        "Liquid AI" => "liquid",
        "Reflection" => "reflection",
        "Prime Intellect" => "prime-intellect",
        "Arcee AI" => "arcee-ai",
        "Thinking Machines" => "thinkingmachines",
        "Xiaomi" => "xiaomi",
        "Korea Telecom" => "kt",
        "Shanghai Innovation Institute" => "nex-agi",
        "Subquadratic" => "subquadratic",
        "Motif Technologies" => "motif-technologies",
        "Meta" => "meta-llama",
        "Amazon" => "amazon",
        "IBM" => "ibm-granite",
        "Reka AI" => "rekaai",
        _ => "",
    }
}
fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}
fn loose(s: &str) -> BTreeSet<String> {
    let drop = [
        "it",
        "instruct",
        "chat",
        "preview",
        "exp",
        "beta",
        "latest",
        "online",
        "free",
        "thinking",
        "reasoning",
        "nonreasoning",
        "non",
        "v1",
        "v2",
        "0",
    ];
    let lower = s.to_lowercase();
    let parts: Vec<&str> = match NON_ALNUM_DOT_RE.as_ref() {
        Some(re) => re.split(&lower).collect(),
        None => vec![lower.as_str()],
    };
    parts
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(|s| match TRAILING_ZERO_RE.as_ref() {
            Some(re) => re.replace(s, "").into_owned(),
            None => s.to_owned(),
        })
        .filter(|s| !drop.contains(&s.as_str()))
        .collect()
}
fn model_name(m: &V) -> &str {
    if s(m, "name").is_empty() {
        s(&m["release"], "name")
    } else {
        s(m, "name")
    }
}
fn match_or<'a>(model: &V, models: &'a [V]) -> (Option<&'a V>, &'static str) {
    let slug = s(&model["release"], "slug");
    let name = model_name(model);
    let want = prefix(s(model, "modelCreatorName"));
    let mut exact = vec![];
    let mut similar = vec![];
    for o in models {
        let id = s(o, "id");
        let (vendor, suffix) = id.split_once('/').unwrap_or((id, ""));
        if id.starts_with('~') || suffix.contains(':') || vendor == "openrouter" {
            continue;
        }
        let same = vendor == want;
        let candidates = [norm(suffix), norm(s(o, "name"))];
        if candidates.contains(&norm(slug)) || candidates.contains(&norm(name)) {
            exact.push((same, o));
        } else if same
            && (loose(slug) == loose(suffix)
                || loose(name) == loose(s(o, "name"))
                || loose(name) == loose(suffix))
        {
            similar.push((same, o));
        }
    }
    for (pool, tier) in [(&mut exact, "exact"), (&mut similar, "loose")] {
        if !pool.is_empty() {
            pool.sort_by(|a, b| {
                b.0.cmp(&a.0).then(
                    b.1["created"]
                        .as_i64()
                        .unwrap_or(0)
                        .cmp(&a.1["created"].as_i64().unwrap_or(0)),
                )
            });
            return (Some(pool[0].1), tier);
        }
    }
    (None, "none")
}
fn strip_variant(s: &str) -> String {
    match PAREN_VARIANT_RE.as_ref() {
        Some(re) => re.replace(s, "").trim().into(),
        None => s.trim().into(),
    }
}
fn provider_names(html: &str) -> Vec<String> {
    let (Some(tr_re), Some(cell_re)) = (TR_RE.as_ref(), CELL_RE.as_ref()) else {
        return vec![];
    };
    let mut names = vec![];
    for row in tr_re.captures_iter(html).skip(2) {
        if let Some(c) = cell_re.captures(&row[1]) {
            let name = text(&c[1]);
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}
fn derive_id(o: Option<&V>, p: &V, creator: &str) -> (Option<String>, &'static str) {
    let Some(o) = o else { return (None, "none") };
    let id = s(o, "id");
    let (vendor, suffix) = id.split_once('/').unwrap_or((id, ""));
    match s(p, "idFormat") {
        "openrouter" => (Some(id.into()), "openrouter"),
        "hf" if !s(o, "hugging_face_id").is_empty() => {
            (Some(s(o, "hugging_face_id").into()), "huggingface")
        }
        "mirror" if vendor == s(p, "openrouterPrefix") => {
            (Some(suffix.into()), "openrouter-mirror")
        }
        "openrouter-suffix" if prefix(creator) == vendor => {
            (Some(suffix.into()), "openrouter-suffix")
        }
        _ => (None, "none"),
    }
}
fn routes(model: &V, o: Option<&V>, tier: &str, names: &[String], providers: &V) -> Vec<V> {
    let mut by_name = BTreeMap::new();
    if let Some(ps) = providers.as_object() {
        for (id, p) in ps {
            if id == "other" {
                continue;
            }
            for name in p["aa_names"].as_array().unwrap_or(&vec![]) {
                if let Some(name) = name.as_str() {
                    by_name.entry(strip_variant(name)).or_insert(id.as_str());
                }
            }
        }
    }
    let mut routes = vec![];
    let mut seen = BTreeSet::new();
    let mut add = |id: &str, api: Option<String>, source: &str, needs: bool| {
        if !seen.insert(id.to_owned()) {
            return;
        }
        let mut r = json!({"providerId":id,"apiModelId":api,"idSource":source});
        if needs {
            r["needsBaseUrl"] = json!(true);
        }
        routes.push(r);
    };
    for name in names {
        if let Some(id) = by_name.get(&strip_variant(name)) {
            let p = &providers[*id];
            if s(p, "kind") == "enterprise" {
                add(id, None, "none", true);
            } else {
                let (api, source) = derive_id(o, p, s(model, "modelCreatorName"));
                add(id, api, source, false);
            }
        }
    }
    if let Some(o) = o {
        add(
            "openrouter",
            Some(s(o, "id").into()),
            &format!("openrouter-{tier}"),
            false,
        );
        if model["isOpenWeights"] == true && !s(o, "hugging_face_id").is_empty() {
            add(
                "huggingface",
                Some(s(o, "hugging_face_id").into()),
                "huggingface",
                false,
            );
        }
    }
    routes
}
fn camel(
    model: &V,
    variants: &[V],
    o: Option<&V>,
    tier: &str,
    names: &[String],
    routes: Vec<V>,
) -> V {
    let best = variants
        .iter()
        .max_by(|a, b| score(a).total_cmp(&score(b)))
        .unwrap_or(model);
    let levels: BTreeSet<_> = variants
        .iter()
        .map(|v| s(v, "suffix"))
        .filter(|s| !s.is_empty())
        .collect();
    json!({"slug":model["release"]["slug"],"name":model_name(model),"levels":levels,"creator":s(model,"modelCreatorName"),"isReasoning":best["isReasoning"].as_bool().unwrap_or(false),"isOpenWeights":model["isOpenWeights"].as_bool().unwrap_or(false),"parametersB":model["parameters"],"intelligenceIndex":best["intelligenceIndex"],"price1mInputTokens":best["price1mInputTokens"],"price1mOutputTokens":best["price1mOutputTokens"],"cacheHitPrice":best["cacheHitPrice"],"contextWindowTokens":model["contextWindowTokens"],"timeToFirstAnswerToken":best["timeToFirstAnswerToken"],"outputSpeed":best["outputSpeed"],"openrouterId":o.map(|v|v["id"].clone()),"openrouterHfId":o.and_then(|v|v["hugging_face_id"].as_str()).filter(|s|!s.is_empty()),"openrouterMatch":tier,"apiProviders":names,"routes":routes})
}
fn write(path: &Path, body: &str) -> Result<()> {
    if let Some(p) = path.parent() {
        if !p.as_os_str().is_empty() {
            fs::create_dir_all(p)?;
        }
    }
    fs::write(path, body)?;
    Ok(())
}
fn report(catalog: &V, scraped: bool) -> String {
    let empty_vec = Vec::new();
    let models = catalog["models"].as_array().unwrap_or(&empty_vec);
    let ready = |r: &&V| !r["apiModelId"].is_null() && r["needsBaseUrl"] != true;
    let mut routable = vec![];
    let mut enterprise = vec![];
    let mut missing = vec![];
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for m in models {
        let rs = m["routes"].as_array().unwrap_or(&empty_vec);
        if rs.iter().any(|r| ready(&r)) {
            routable.push(m);
            for r in rs.iter().filter(ready) {
                *counts.entry(s(r, "providerId").into()).or_default() += 1;
            }
        } else if rs.iter().any(|r| r["needsBaseUrl"] == true) {
            enterprise.push(m);
        }
        if rs.is_empty()
            || rs
                .iter()
                .all(|r| s(r, "idSource") == "none" && r["needsBaseUrl"] != true)
        {
            missing.push(m);
        }
    }
    let mut out=format!("# Artificial Analysis leaderboard → callable models\n\nGenerated {} by `build_aa_catalog` from [Artificial Analysis]({LB}) and the OpenRouter public index.\n\n| | count |\n|---|---:|\n| Model releases | {} |\n| Reachable through a static endpoint | {} |\n| Enterprise endpoints only | {} |\n| No public API route known | {} |\n| Open-weights models | {} |\n\nExisting harness configs are preserved; this utility does not write or delete them.\n\n",s(catalog,"fetchedAt"),models.len(),routable.len(),enterprise.len(),missing.len(),models.iter().filter(|m|m["isOpenWeights"]==true).count());
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out.push_str(&format!(
        "Routes by provider: {}\n\n",
        counts
            .iter()
            .map(|(k, v)| format!("`{k}` {v}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    for (title, ms) in [
        ("Enterprise / account-specific endpoints", enterprise),
        ("No public API route yet", missing),
    ] {
        if ms.is_empty() {
            continue;
        }
        out.push_str(&format!("## {title}\n\n"));
        for m in ms {
            out.push_str(&format!("- {} ({})\n", s(m, "name"), s(m, "creator")));
        }
        out.push('\n');
    }
    if !scraped {
        out.push_str("Provider lists came from OpenRouter only; use `--providers` to include Artificial Analysis provider pages.\n");
    }
    out
}
fn main() -> Result<()> {
    let args = Args::parse();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("leftafewthingsout-aa-catalog/1.0")
        .build()?;
    eprintln!("[1/4] leaderboard {LB}");
    let html = cached(&args, &client, "leaderboard.html", LB)?;
    let mut models = parse_leaderboard(&html);
    if models.is_empty() {
        eprintln!("RSC payload not found; using table fallback");
        models = parse_table(&html);
    }
    anyhow::ensure!(!models.is_empty(), "no models parsed");
    eprintln!("{} model entries", models.len());
    eprintln!("[2/4] OpenRouter index {OR}");
    let or: V = serde_json::from_str(&cached(&args, &client, "openrouter_models.json", OR)?)?;
    let or_models = or["data"]
        .as_array()
        .context("OpenRouter index missing data")?;
    let mut groups: BTreeMap<String, Vec<V>> = BTreeMap::new();
    for model in models {
        groups
            .entry(s(&model["release"], "slug").into())
            .or_default()
            .push(model);
    }
    let mut aa = BTreeMap::new();
    if args.providers {
        eprintln!("[3/4] scraping {} provider pages", groups.len());
        for slug in groups.keys() {
            anyhow::ensure!(
                slug.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "unsafe model slug: {slug}"
            );
            let name = format!("providers_{slug}.html");
            if args.offline {
                aa.insert(
                    slug.clone(),
                    provider_names(&cached(&args, &client, &name, "")?),
                );
            } else {
                match cached(
                    &args,
                    &client,
                    &name,
                    &format!("https://artificialanalysis.ai/models/{slug}/providers"),
                ) {
                    Ok(html) => {
                        aa.insert(slug.clone(), provider_names(&html));
                    }
                    Err(e) => eprintln!("Provider page failed for {slug}: {e}"),
                }
            }
        }
    } else {
        eprintln!("[3/4] skipping provider-page scrape");
    }
    eprintln!("[4/4] building routes");
    let provider_data: V = serde_json::from_str(&fs::read_to_string(&args.provider_definitions)?)?;
    let providers = &provider_data["providers"];
    anyhow::ensure!(
        providers.is_object(),
        "provider definitions must contain providers object"
    );
    let mut output = vec![];
    let mut tiers: BTreeMap<&str, usize> = BTreeMap::new();
    for (slug, variants) in groups {
        let Some(rep) = variants.iter().max_by(|a, b| {
            score(a)
                .total_cmp(&score(b))
                .then(s(a, "name").cmp(s(b, "name")))
        }) else {
            continue;
        };
        let (matched, tier) = match_or(rep, or_models);
        *tiers.entry(tier).or_default() += 1;
        let names = aa.get(&slug).cloned().unwrap_or_default();
        let rs = routes(rep, matched, tier, &names, providers);
        output.push(camel(rep, &variants, matched, tier, &names, rs));
    }
    output.sort_by(|a, b| {
        score(b)
            .total_cmp(&score(a))
            .then(s(a, "name").cmp(s(b, "name")))
    });
    let catalog = json!({"source":"Artificial Analysis LLM Leaderboard + OpenRouter public model index","leaderboardUrl":LB,"fetchedAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs,false),"providers":providers,"models":output});
    write(
        &args.output,
        &format!("{}\n", serde_json::to_string_pretty(&catalog)?),
    )?;
    write(&args.report, &report(&catalog, args.providers))?;
    println!("OpenRouter match tiers: {}", json!(tiers));
    println!("wrote {} ({} models)", args.output.display(), output.len());
    println!(
        "wrote {}; existing harness configs unchanged",
        args.report.display()
    );
    Ok(())
}
