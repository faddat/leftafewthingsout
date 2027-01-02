#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod catalog;
pub mod dead_letter;

use anyhow::Result;
use clap::Parser;
use dead_letter::{IntakeFailure, QuarantineStore};
use rayon::prelude::*;
use regex::Regex;
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub const RAW: &str = "https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main";

fn cached_regex(
    slot: &'static OnceLock<std::result::Result<Regex, String>>,
    pat: &str,
) -> Result<&'static Regex> {
    match slot.get_or_init(|| Regex::new(pat).map_err(|e| e.to_string())) {
        Ok(re) => Ok(re),
        Err(e) => Err(anyhow::anyhow!("invalid regex `{pat}`: {e}")),
    }
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("lts-intake-rs/1.0")
        .build()?)
}
pub fn get(c: &Client, u: &str) -> Result<Value> {
    Ok(c.get(u).send()?.error_for_status()?.json()?)
}
pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
pub fn num(v: &Value, k: &str, d: i64) -> i64 {
    v[k].as_i64().filter(|x| *x != 0).unwrap_or(d)
}
pub fn valid(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}
pub fn excluded(id: &str) -> bool {
    ["Erdos128", "erdos_128", "Erdos697"]
        .iter()
        .any(|x| id.contains(x))
        || !valid(id)
}
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}
fn workspace_parent() -> PathBuf {
    let r = root();
    r.parent().map(Path::to_path_buf).unwrap_or(r)
}
#[derive(Parser)]
pub struct HarvestArgs {
    #[arg(long, default_value_os_t = workspace_parent().join("oma_live"))]
    pub oma_dir: PathBuf,
    #[arg(long, default_value_os_t = root())]
    pub out_dir: PathBuf,
    #[arg(long, default_value_os_t = workspace_parent().join("lts_receipts/receipts.tsv"))]
    pub receipts: PathBuf,
    #[arg(long, default_value_t = 15)]
    pub commits: usize,
    #[arg(long, default_value_t = 300)]
    pub max_fetch: usize,
}
fn receipt_ids(a: &HarvestArgs) -> HashSet<String> {
    let mut out = HashSet::new();
    for p in [
        a.receipts.clone(),
        a.oma_dir.join("receipts.tsv"),
        a.oma_dir
            .parent()
            .unwrap_or(Path::new("."))
            .join("lts_receipts/receipts.tsv"),
    ] {
        if let Ok(t) = fs::read_to_string(p) {
            for l in t.lines() {
                let cols: Vec<_> = l.split('\t').collect();
                for i in [2, 4] {
                    if let Some(v) = cols.get(i) {
                        let id = v
                            .trim()
                            .trim_start_matches("proofs/")
                            .trim_end_matches(".lean");
                        if valid(id) {
                            out.insert(id.to_owned());
                        }
                    }
                }
            }
        }
    }
    out
}
pub fn write_jsonl(p: &Path, rows: &[Value]) -> Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let mut f = fs::File::create(p)?;
    for r in rows {
        writeln!(f, "{r}")?;
    }
    Ok(())
}
pub fn read_jsonl(p: &Path) -> Vec<Value> {
    fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}
fn github(c: &Client, url: &str) -> Result<Value> {
    let tok = std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("gh")
                .args(["auth", "token"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        });
    let mut r = c.get(url);
    if let Some(t) = tok {
        r = r.bearer_auth(t);
    }
    Ok(r.send()?.error_for_status()?.json()?)
}

fn fetch_statement(
    c: &Client,
    a: &HarvestArgs,
    id: &str,
    fresh: bool,
) -> std::result::Result<String, IntakeFailure> {
    if excluded(id) {
        return Err(IntakeFailure::InvalidOrExcludedId(format!(
            "problem id `{id}` is invalid or excluded"
        )));
    }
    let head = c
        .head(format!("{RAW}/proofs/{id}.lean"))
        .timeout(Duration::from_secs(8))
        .send()
        .map_err(|e| IntakeFailure::Transport(format!("proof HEAD failed: {e}")))?;
    let head_status = head.status().as_u16();
    if head_status == 200 {
        return Err(IntakeFailure::AlreadyClosed(format!(
            "proofs/{id}.lean already exists upstream"
        )));
    }
    if head_status != 404 {
        return Err(IntakeFailure::HttpStatus {
            status: head_status,
            detail: "unexpected status on proof HEAD check".to_owned(),
        });
    }
    let p = a.oma_dir.join("statements").join(format!("{id}.lean"));
    if !fresh {
        if let Ok(t) = fs::read_to_string(&p) {
            if t.len() > 20 {
                return Ok(t);
            }
        }
    }
    let resp = c
        .get(format!("{RAW}/statements/{id}.lean"))
        .send()
        .map_err(|e| IntakeFailure::Transport(format!("statement GET failed: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(IntakeFailure::HttpStatus {
            status: status.as_u16(),
            detail: format!("statement GET returned HTTP {}", status.as_u16()),
        });
    }
    let t = resp
        .text()
        .map_err(|e| IntakeFailure::Transport(format!("statement body read failed: {e}")))?;
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(e) = fs::write(&p, &t) {
        return Err(IntakeFailure::Transport(format!(
            "failed caching statement {}: {e}",
            p.display()
        )));
    }
    Ok(t)
}

pub fn compact(id: &str, pts: i64, t: &str) -> Result<Option<Value>> {
    static FORBIDDEN_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    static DEFS_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    static CORRECTION_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();

    let Some(idx) = t.find("theorem main") else {
        return Ok(None);
    };
    if cached_regex(&FORBIDDEN_RE, r"\b(sorry|admit|axiom)\b")?.is_match(&t[..idx]) {
        return Ok(None);
    }
    let lines = t
        .lines()
        .filter(|l| {
            !l.trim().is_empty() && !l.trim().starts_with("--") && !l.trim().starts_with("/-")
        })
        .count();
    let defs = cached_regex(
        &DEFS_RE,
        r"(?m)^\s*(?:def|noncomputable def|structure|class|inductive|abbrev)\b",
    )?
    .find_iter(&t[..idx])
    .count();
    let mut bonus = if cached_regex(&CORRECTION_RE, r"-c[2-9]$")?.is_match(id) {
        25.0
    } else {
        0.0
    };
    bonus += if ["mo-5", "mse-5", "mse-4"].iter().any(|p| id.starts_with(p)) {
        15.0
    } else if ["mo-4", "mo-3", "mse-"].iter().any(|p| id.starts_with(p)) {
        10.0
    } else if id.starts_with("arxiv-") {
        8.0
    } else {
        0.0
    };
    Ok(Some(json!({
        "id": id,
        "liquid_points": pts,
        "code_lines": lines,
        "custom_defs": defs,
        "score": pts as f64 + bonus - lines.saturating_sub(18) as f64 * 1.2 - defs as f64 * 6.0
    })))
}

pub fn mo(id: &str) -> bool {
    ["mo-", "mse-", "arxiv-"].iter().any(|p| id.starts_with(p))
}

/// Filter, deduplicate, and priority-sort local queue JSONL rows for MO/MSE/arXiv roots.
pub fn filter_local_queue_rows(
    rows: Vec<Value>,
    done: &HashSet<String>,
    already_seen: &HashSet<String>,
    quarantined: &HashSet<String>,
    min_points: i64,
    max_points: i64,
    limit: usize,
) -> Vec<Value> {
    let mut deduped = HashSet::new();
    let mut local: Vec<Value> = rows
        .into_iter()
        .filter(|r| {
            let id = s(r, "id");
            let pts = num(r, "liquid_points", num(r, "points", 40));
            mo(id)
                && !excluded(id)
                && !done.contains(id)
                && !already_seen.contains(id)
                && !quarantined.contains(id)
                && (min_points..=max_points).contains(&pts)
                && deduped.insert(id.to_owned())
        })
        .collect();
    local.sort_by_key(|r| {
        let id = s(r, "id");
        std::cmp::Reverse((
            id.starts_with("mse-5"),
            id.starts_with("mo-5"),
            id.starts_with("mse-4"),
            id.starts_with("mo-4"),
            num(r, "liquid_points", num(r, "points", 40)),
        ))
    });
    local.truncate(limit);
    local
}

/// Read a queue JSONL file from disk and apply [`filter_local_queue_rows`].
pub fn filter_queue_jsonl(
    path: &Path,
    done: &HashSet<String>,
    already_seen: &HashSet<String>,
    quarantined: &HashSet<String>,
    min_points: i64,
    max_points: i64,
    limit: usize,
) -> Vec<Value> {
    filter_local_queue_rows(
        read_jsonl(path),
        done,
        already_seen,
        quarantined,
        min_points,
        max_points,
        limit,
    )
}

pub fn harvest_latest() -> Result<()> {
    let a = HarvestArgs::parse();
    let c = client()?;
    fs::create_dir_all(a.oma_dir.join("statements"))?;
    let done = receipt_ids(&a);
    let dlq_path = a.out_dir.join("queues/dead_letter.jsonl");
    let mut quarantine = QuarantineStore::load_permanent(&dlq_path)?;
    let commits = github(
        &c,
        &format!(
            "https://api.github.com/repos/lefttosolve2/open-math-agents/commits?path=statements&per_page={}",
            a.commits
        ),
    )?;
    let mut ids = BTreeMap::new();
    for co in commits.as_array().unwrap_or(&vec![]).iter().take(a.commits) {
        if let Ok(v) = github(
            &c,
            &format!(
                "https://api.github.com/repos/lefttosolve2/open-math-agents/commits/{}",
                s(co, "sha")
            ),
        ) {
            for f in v["files"].as_array().unwrap_or(&vec![]) {
                if let Some(id) = s(f, "filename")
                    .strip_prefix("statements/")
                    .and_then(|v| v.strip_suffix(".lean"))
                {
                    if !done.contains(id) && !excluded(id) && !quarantine.is_quarantined(id) {
                        ids.entry(id.to_owned())
                            .or_insert(co["commit"]["committer"]["date"].clone());
                    }
                }
            }
        }
    }
    let results: Vec<(String, Value, std::result::Result<String, IntakeFailure>)> = ids
        .par_iter()
        .map(|(id, date)| {
            let res = fetch_statement(&c, &a, id, true);
            (id.clone(), date.clone(), res)
        })
        .collect();
    let mut rows = Vec::new();
    for (id, date, res) in results {
        match res {
            Ok(t) => {
                if compact(&id, 46, &t)?.is_some() {
                    rows.push(json!({
                        "id": id,
                        "commit_date": date,
                        "code_lines": t.lines().filter(|l| !l.trim().is_empty() && !l.trim().starts_with("--")).count(),
                        "liquid_points": 46
                    }));
                } else if let Some(failure) = dead_letter::classify_statement_failure(&id, &t)? {
                    quarantine.record(&id, &failure);
                }
            }
            Err(failure) => {
                quarantine.record(&id, &failure);
            }
        }
    }
    if !quarantine.permanent_records().is_empty() {
        quarantine.flush_permanent(&dlq_path)?;
    }
    rows.sort_by(|a, b| {
        s(b, "commit_date")
            .cmp(s(a, "commit_date"))
            .then(num(a, "code_lines", 0).cmp(&num(b, "code_lines", 0)))
    });
    let p = a.out_dir.join("queues/live_hot_last_hour.jsonl");
    write_jsonl(&p, &rows)?;
    println!(
        "Wrote {} verified open statements to {}",
        rows.len(),
        p.display()
    );
    Ok(())
}

pub fn harvest_fresh() -> Result<()> {
    let a = HarvestArgs::parse();
    let c = client()?;
    fs::create_dir_all(a.oma_dir.join("statements"))?;
    let done = receipt_ids(&a);
    let dlq_path = a.out_dir.join("queues/dead_letter.jsonl");
    let mut quarantine = QuarantineStore::load_permanent(&dlq_path)?;
    let mut ids = BTreeMap::<String, i64>::new();
    for q in [
        "sort=newest&limit=200",
        "q=mo-51&limit=100",
        "q=mo-50&limit=100",
        "q=mo-4&limit=100",
        "q=mse-5&limit=100",
        "q=mse-4&limit=100",
        "q=mse-3&limit=100",
        "q=arxiv-2&limit=100",
        "q=-c2&limit=200",
        "q=-c3&limit=200",
    ] {
        if let Ok(v) = get(
            &c,
            &format!("https://lefttosolve.com/api/problems?status=open&{q}"),
        ) {
            let items = v
                .as_array()
                .or_else(|| v["problems"].as_array())
                .or_else(|| v["items"].as_array());
            for it in items.into_iter().flatten() {
                let id = s(it, "id");
                if mo(id)
                    && !excluded(id)
                    && !done.contains(id)
                    && !quarantine.is_quarantined(id)
                    && it["solved"] != true
                    && it["pending"] != true
                {
                    let pts = num(it, "points", num(it, "liquid_points", 40));
                    ids.entry(id.into())
                        .and_modify(|p| *p = (*p).max(pts))
                        .or_insert(pts);
                }
            }
        }
    }
    let already_seen: HashSet<String> = ids.keys().cloned().collect();
    let quarantined_ids = quarantine.quarantined_ids();
    let local = filter_queue_jsonl(
        &a.out_dir.join("queues/live_liquid_roots.jsonl"),
        &done,
        &already_seen,
        &quarantined_ids,
        25,
        75,
        300,
    );
    for r in local {
        ids.insert(
            s(&r, "id").into(),
            num(&r, "liquid_points", num(&r, "points", 40)),
        );
    }
    let fetched: Vec<(String, i64, std::result::Result<String, IntakeFailure>)> = ids
        .par_iter()
        .map(|(id, pts)| (id.clone(), *pts, fetch_statement(&c, &a, id, false)))
        .collect();
    let mut rows = Vec::new();
    for (id, pts, res) in fetched {
        match res {
            Ok(t) => {
                if let Some(row) = compact(&id, pts, &t)? {
                    rows.push(row);
                } else if let Some(failure) = dead_letter::classify_statement_failure(&id, &t)? {
                    quarantine.record(&id, &failure);
                }
            }
            Err(failure) => {
                quarantine.record(&id, &failure);
            }
        }
    }
    if !quarantine.permanent_records().is_empty() {
        quarantine.flush_permanent(&dlq_path)?;
    }
    rows.sort_by(|a, b| {
        b["score"]
            .as_f64()
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a["score"].as_f64().unwrap_or(f64::NEG_INFINITY))
            .then(num(a, "code_lines", 0).cmp(&num(b, "code_lines", 0)))
            .then(num(b, "liquid_points", 0).cmp(&num(a, "liquid_points", 0)))
    });
    let p = a.out_dir.join("queues/live_fresh_mo_mse_arxiv.jsonl");
    write_jsonl(&p, &rows)?;
    println!("Wrote {} ranked roots to {}", rows.len(), p.display());
    Ok(())
}

pub fn watcher_score(it: &Value, t: &str) -> Result<Option<Value>> {
    static SORRY_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    static DEFS_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    static CONCRETE_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    static HEAVY_RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();

    if !t.contains("sorry") && !t.contains("theorem main") {
        return Ok(None);
    }
    let pre = t
        .split("theorem main")
        .next()
        .filter(|_| t.contains("theorem main"))
        .unwrap_or("");
    if cached_regex(&SORRY_RE, r"\bsorry\b")?.is_match(pre) || t.chars().count() > 12000 {
        return Ok(None);
    }
    let id = s(it, "id");
    let sz = t.chars().count();
    let pts = num(
        it,
        "liquid_points",
        if id.starts_with("mo-") {
            47
        } else if id.starts_with("oeis-") {
            32
        } else {
            50
        },
    );
    let defs = cached_regex(
        &DEFS_RE,
        r"(?m)^(?:noncomputable\s+)?(?:def|structure|inductive|abbrev)\s+",
    )?
    .find_iter(t)
    .count();
    let concrete = cached_regex(
        &CONCRETE_RE,
        r"\b(?:ℕ|ℤ|Nat\.Prime|Finset|Fin\s+\d|Polynomial|Matrix|SimpleGraph)\b",
    )?
    .is_match(t);
    let heavy = cached_regex(
        &HEAVY_RE,
        "RiemannZeta|ModularForm|EllipticCurve|Sheaf|Scheme|DerivedCategory|Cohomology|Manifold|NavierStokes",
    )?
    .is_match(t);
    let recent = it["is_recent_commit"] == true;
    let agents = num(it, "liveAgents", 0);
    let ev = pts as f64
        * if recent { 1.6 } else { 1.0 }
        * if agents == 0 { 1.25 } else { 0.7 }
        * if concrete { 1.25 } else { 1.0 }
        * if heavy { 0.55 } else { 1.0 }
        / (1.0 + sz as f64 / 4500.0 + 0.12 * defs as f64);
    Ok(Some(json!({
        "id": id,
        "repo_path": format!("proofs/{id}.lean"),
        "target_type": "root",
        "liquid_points": pts,
        "difficulty": num(it, "difficulty", 55),
        "kind": it.get("kind").unwrap_or(&json!("open")),
        "liveAgents": agents,
        "is_recent_commit": recent,
        "discovery": s(it, "discovery"),
        "statement_bytes": sz,
        "n_defs": defs,
        "concrete_nat_int": concrete,
        "has_quantifier": t.contains(['∀', '∃']),
        "ev_score": (ev * 1000.0).round() / 1000.0,
        "title": s(it, "title").chars().take(120).collect::<String>()
    })))
}

pub fn live_watch() -> Result<()> {
    let a = HarvestArgs::parse();
    let c = client()?;
    let start = Instant::now();
    fs::create_dir_all(a.oma_dir.join("statements"))?;
    let mut done = receipt_ids(&a);
    let dlq_path = a.out_dir.join("queues/dead_letter.jsonl");
    let mut quarantine = QuarantineStore::load_permanent(&dlq_path)?;
    if let Ok(o) = Command::new("git")
        .args(["-C"])
        .arg(&a.oma_dir)
        .args(["ls-tree", "-r", "--name-only", "HEAD", "proofs"])
        .output()
    {
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            if let Some(id) = Path::new(l).file_stem().and_then(|s| s.to_str()) {
                done.insert(id.to_owned());
            }
        }
    }
    if let Ok(v) = get(&c, "https://lefttosolve.com/api/solved?limit=250") {
        for r in v["solved"].as_array().into_iter().flatten() {
            done.insert(s(r, "problem_id").into());
        }
    }
    let mut ids = BTreeMap::new();
    for q in ["-c2", "-c3"] {
        let mut offset = 0;
        for _ in 0..4 {
            let Ok(v) = get(
                &c,
                &format!(
                    "https://lefttosolve.com/api/problems?q={q}&unsolved=1&limit=200&offset={offset}"
                ),
            ) else {
                break;
            };
            let rows = v["items"].as_array().cloned().unwrap_or_default();
            for mut it in rows.iter().cloned() {
                let id = s(&it, "id").to_owned();
                if !excluded(&id)
                    && it["solved"] != true
                    && it["pending"] != true
                    && (id.contains("-c2") || id.contains("-c3"))
                {
                    it["discovery"] = json!(format!("live_api_{q}"));
                    it["is_recent_commit"] = json!(false);
                    ids.insert(id, it);
                }
            }
            offset += rows.len();
            if rows.len() < 200 || offset >= num(&v, "total", 0) as usize {
                break;
            }
        }
    }
    let re = Regex::new(r"\b((?:mo|oeis|mse|arxiv|opg|wp|wpc)-[A-Za-z0-9_-]+)\b")?;
    for page in 1..=3 {
        let Ok(v) = github(
            &c,
            &format!(
                "https://api.github.com/repos/lefttosolve2/open-math-agents/commits?path=statements&per_page=100&page={page}"
            ),
        ) else {
            break;
        };
        for co in v.as_array().into_iter().flatten() {
            let msg = s(&co["commit"], "message");
            for cap in re.captures_iter(msg) {
                let id = &cap[1];
                if !excluded(id) {
                    ids.entry(id.into()).or_insert(json!({
                        "id": id,
                        "title": msg.chars().take(100).collect::<String>(),
                        "difficulty": 55,
                        "kind": "open",
                        "liveAgents": 0,
                        "discovery": "gh_commits_statements"
                    }))["is_recent_commit"] = json!(true);
                }
            }
        }
    }
    let raw = ids.len();
    let (catalog, _, _) = catalog::catalog(&a.oma_dir)?;
    let correction_re = Regex::new(r"-c\d+$")?;
    for (id, v) in ids.iter_mut() {
        let base = correction_re.replace(id, "");
        if let Some(p) = catalog.get(id).or_else(|| catalog.get(base.as_ref())) {
            if num(p, "points", 0) > 0 {
                v["liquid_points"] = p["points"].clone();
                v["difficulty"] = p["difficulty"].clone();
            }
        }
    }
    let twins: Value = fs::read_to_string(a.oma_dir.join("data/twins.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let mut twin_done = HashSet::new();
    if let Some(pairs) = twins.as_array() {
        for p in pairs {
            if let Some(pair) = p.as_array() {
                if pair.len() == 2 {
                    let a = pair[0].as_str().unwrap_or("");
                    let b = pair[1].as_str().unwrap_or("");
                    if done.contains(a) {
                        twin_done.insert(b.to_string());
                    }
                    if done.contains(b) {
                        twin_done.insert(a.to_string());
                    }
                }
            }
        }
    }
    if let Some(map) = twins.as_object() {
        for (a, b) in map {
            let b = b.as_str().unwrap_or("");
            if done.contains(a) {
                twin_done.insert(b.into());
            }
            if done.contains(b) {
                twin_done.insert(a.clone());
            }
        }
    }
    let mut candidates: Vec<_> = ids
        .into_iter()
        .filter(|(id, _)| {
            !done.contains(id) && !twin_done.contains(id) && !quarantine.is_quarantined(id)
        })
        .map(|(id, mut v)| {
            if num(&v, "liquid_points", 0) == 0 {
                v["liquid_points"] = json!(num(
                    &v,
                    "points",
                    if id.starts_with("mo-") {
                        47
                    } else if id.starts_with("oeis-") {
                        30
                    } else {
                        50
                    }
                ));
            }
            v
        })
        .collect();
    candidates.sort_by_key(|v| {
        let id = s(v, "id");
        let correction = ["-c2", "-c3", "-c4"].iter().any(|s| id.ends_with(s));
        (
            ["wpc-", "wp-", "opg-"].iter().any(|p| id.starts_with(p)) && !correction,
            !correction,
            !mo(id),
            v["is_recent_commit"] != true,
            num(v, "liveAgents", 0),
            -num(v, "liquid_points", 0),
            id.to_owned(),
        )
    });
    let open = candidates.len();
    let fetched_results: Vec<(Value, std::result::Result<String, IntakeFailure>)> = candidates
        .par_iter()
        .take(a.max_fetch)
        .map(|it| {
            let res = fetch_statement(&c, &a, s(it, "id"), false);
            (it.clone(), res)
        })
        .collect();
    let mut fetched = 0usize;
    let mut rows = Vec::new();
    for (it, res) in fetched_results {
        let id = s(&it, "id").to_owned();
        match res {
            Ok(t) => {
                fetched += 1;
                if let Some(scored) = watcher_score(&it, &t)? {
                    rows.push(scored);
                } else if let Some(failure) = dead_letter::classify_statement_failure(&id, &t)? {
                    quarantine.record(&id, &failure);
                }
            }
            Err(failure) => {
                quarantine.record(&id, &failure);
            }
        }
    }
    if !quarantine.permanent_records().is_empty() {
        quarantine.flush_permanent(&dlq_path)?;
    }
    rows.sort_by(|a, b| {
        b["ev_score"]
            .as_f64()
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a["ev_score"].as_f64().unwrap_or(f64::NEG_INFINITY))
            .then(num(b, "liquid_points", 0).cmp(&num(a, "liquid_points", 0)))
            .then(num(a, "statement_bytes", 0).cmp(&num(b, "statement_bytes", 0)))
            .then(s(a, "id").cmp(s(b, "id")))
    });
    let mos: Vec<_> = rows.iter().filter(|r| mo(s(r, "id"))).cloned().collect();
    let oeis: Vec<_> = rows
        .iter()
        .filter(|r| s(r, "id").starts_with("oeis-"))
        .cloned()
        .collect();
    for (name, r) in [
        ("live_hot_c2_and_new", &rows),
        ("live_hot_mo_c2", &mos),
        ("live_hot_oeis_c2", &oeis),
    ] {
        write_jsonl(&a.out_dir.join(format!("queues/{name}.jsonl")), r)?;
    }
    let stats = json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "elapsed_sec": start.elapsed().as_secs_f64(),
        "raw_harvested": raw,
        "open_after_dedupe": open,
        "statements_fetched": fetched,
        "cpu_precheck_passed": rows.len(),
        "hot_mo_c2_count": mos.len(),
        "hot_oeis_c2_count": oeis.len(),
        "dead_letter_permanent": quarantine.permanent_records().len(),
        "fetch_transient_failures": quarantine.transient_records().len(),
        "top_10": rows.iter().take(10).map(|r| json!({
            "id": r["id"],
            "pts": r["liquid_points"],
            "ev": r["ev_score"],
            "sz": r["statement_bytes"],
            "recent": r["is_recent_commit"]
        })).collect::<Vec<_>>()
    });
    fs::create_dir_all(a.out_dir.join("runs"))?;
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(a.out_dir.join("runs/watcher_log.jsonl"))?,
        "{stats}"
    )?;
    println!("{}", serde_json::to_string_pretty(&stats)?);
    Ok(())
}
pub fn entry(f: fn() -> Result<()>) {
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(24)
        .build_global();
    if let Err(e) = f() {
        eprintln!("{e:#}");
        std::process::exit(1)
    }
}

pub fn exclusive_lock(path: &Path) -> Result<fs::File> {
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    fs2::FileExt::try_lock_exclusive(&f)
        .map_err(|e| anyhow::anyhow!("Another process owns {}: {e}", path.display()))?;
    Ok(f)
}
pub fn durable_json(path: &Path, value: &Value) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_and_excluded_problem_ids() {
        assert!(valid("mo-51234-c2"));
        assert!(valid("mse-49999"));
        assert!(valid("Erdos.variants.1"));
        assert!(!valid(""));
        assert!(!valid("."));
        assert!(!valid(".."));
        assert!(!valid("../etc/passwd"));
        assert!(!valid("mo 123"));
        assert!(!valid("mo/123"));

        assert!(!excluded("mo-51234"));
        assert!(excluded("Erdos128"));
        assert!(excluded("foo_erdos_128_bar"));
        assert!(excluded("Erdos697"));
        assert!(excluded("../escape"));
    }

    #[test]
    fn jsonl_round_trip_skips_corrupt_and_blank_lines() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("queues/sample.jsonl");
        let rows = vec![
            json!({"id": "mo-50001", "liquid_points": 50}),
            json!({"id": "mse-50002", "liquid_points": 42}),
        ];
        write_jsonl(&path, &rows)?;
        // Append corrupt and blank lines to verify resilient reading.
        let mut f = fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(f)?;
        writeln!(f, "{{not valid json")?;
        writeln!(f, "{{\"id\":\"arxiv-2501\",\"liquid_points\":35}}")?;

        let parsed = read_jsonl(&path);
        assert_eq!(parsed.len(), 3);
        assert_eq!(s(&parsed[0], "id"), "mo-50001");
        assert_eq!(s(&parsed[1], "id"), "mse-50002");
        assert_eq!(s(&parsed[2], "id"), "arxiv-2501");
        Ok(())
    }

    #[test]
    fn filter_queue_jsonl_filters_deduplicates_quarantines_and_prioritizes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("queues/live_liquid_roots.jsonl");
        write_jsonl(
            &path,
            &[
                json!({"id": "oeis-A000045", "liquid_points": 40}), // non-mo/mse/arxiv
                json!({"id": "mo-50001", "liquid_points": 45}),     // valid mo-5
                json!({"id": "mo-50001", "liquid_points": 70}),     // duplicate ID (first kept)
                json!({"id": "mse-50002", "liquid_points": 40}),    // top priority mse-5
                json!({"id": "mse-40003", "points": 55}),           // fallback `points` field
                json!({"id": "mo-40004", "liquid_points": 50}),     // done -> filtered
                json!({"id": "mo-50005", "liquid_points": 50}),     // already_seen -> filtered
                json!({"id": "mo-50006", "liquid_points": 50}),     // quarantined -> filtered
                json!({"id": "arxiv-2501", "liquid_points": 20}),   // below min_points
                json!({"id": "arxiv-2502", "liquid_points": 90}),   // above max_points
                json!({"id": "arxiv-2503", "liquid_points": 60}),   // valid arxiv
                json!({"id": "mo-Erdos128", "liquid_points": 50}),  // excluded substring
            ],
        )?;

        let done: HashSet<String> = ["mo-40004".to_owned()].into_iter().collect();
        let seen: HashSet<String> = ["mo-50005".to_owned()].into_iter().collect();
        let quarantined: HashSet<String> = ["mo-50006".to_owned()].into_iter().collect();

        let filtered = filter_queue_jsonl(&path, &done, &seen, &quarantined, 25, 75, 10);
        let ids: Vec<&str> = filtered.iter().map(|r| s(r, "id")).collect();
        assert_eq!(ids, vec!["mse-50002", "mo-50001", "mse-40003", "arxiv-2503"]);

        // Verify limit truncation works.
        let limited = filter_queue_jsonl(&path, &done, &seen, &quarantined, 25, 75, 2);
        let limited_ids: Vec<&str> = limited.iter().map(|r| s(r, "id")).collect();
        assert_eq!(limited_ids, vec!["mse-50002", "mo-50001"]);
        Ok(())
    }

    #[test]
    fn compact_scores_clean_statements_and_rejects_bad_preambles() -> Result<()> {
        let clean = "import Mathlib\n\ntheorem main (n : ℕ) : n = n := by\n  sorry\n";
        let scored = compact("mo-51001-c2", 46, clean)?
            .ok_or_else(|| anyhow::anyhow!("expected scored row"))?;
        assert_eq!(s(&scored, "id"), "mo-51001-c2");
        assert_eq!(scored["custom_defs"].as_u64(), Some(0));
        // 46 base + 25 (-c2 bonus) + 15 (mo-5 prefix) = 86.0
        assert_eq!(scored["score"].as_f64(), Some(86.0));

        // Forbidden sorry/admit/axiom before theorem main must be rejected.
        let bad_sorry = "lemma helper : True := by sorry\ntheorem main : True := by sorry\n";
        assert!(compact("mo-51002", 46, bad_sorry)?.is_none());

        let bad_axiom = "axiom fake : False\ntheorem main : True := by sorry\n";
        assert!(compact("mo-51003", 46, bad_axiom)?.is_none());

        // Missing theorem main must be rejected.
        assert!(compact("mo-51004", 46, "import Mathlib\ndef x := 1\n")?.is_none());
        Ok(())
    }

    #[test]
    fn watcher_score_ranks_concrete_recent_above_heavy_and_rejects_oversized() -> Result<()> {
        let concrete_stmt = "import Mathlib\n\ntheorem main : ∀ n : ℕ, n + 0 = n := by\n  sorry\n";
        let heavy_stmt = "import Mathlib\n\n-- RiemannZeta\ntheorem main : True := by\n  sorry\n";
        let item_recent = json!({
            "id": "mo-52001",
            "liquid_points": 50,
            "is_recent_commit": true,
            "liveAgents": 0,
            "discovery": "gh_commits_statements",
            "title": "Concrete Nat problem"
        });
        let item_heavy = json!({
            "id": "mo-52002",
            "liquid_points": 50,
            "is_recent_commit": false,
            "liveAgents": 2,
            "discovery": "live_api_-c2",
            "title": "Heavy zeta problem"
        });
        let a = watcher_score(&item_recent, concrete_stmt)?
            .ok_or_else(|| anyhow::anyhow!("expected concrete score"))?;
        let b = watcher_score(&item_heavy, heavy_stmt)?
            .ok_or_else(|| anyhow::anyhow!("expected heavy score"))?;
        assert_eq!(a["concrete_nat_int"], json!(true));
        assert_eq!(a["has_quantifier"], json!(true));
        assert!(a["ev_score"].as_f64().unwrap_or(0.0) > b["ev_score"].as_f64().unwrap_or(0.0));

        // Oversized statement (> 12000 chars) rejected.
        let huge = format!("-- {}\ntheorem main : True := by sorry\n", "x".repeat(12_005));
        assert!(watcher_score(&item_recent, &huge)?.is_none());
        Ok(())
    }

    #[test]
    fn durable_json_and_exclusive_lock_work_offline() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let json_path = tmp.path().join("state.json");
        let payload = json!({"ok": true, "count": 42});
        durable_json(&json_path, &payload)?;
        let read_back: Value = serde_json::from_str(&fs::read_to_string(&json_path)?)?;
        assert_eq!(read_back, payload);

        let lock_path = tmp.path().join("test.lock");
        let _guard = exclusive_lock(&lock_path)?;
        assert!(exclusive_lock(&lock_path).is_err());
        Ok(())
    }

    #[test]
    fn offline_sample_queue_fixture_loads_and_validates() -> Result<()> {
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("sample_queue.jsonl");
        assert!(
            fixture_path.is_file(),
            "missing fixture file at {}",
            fixture_path.display()
        );

        let rows = read_jsonl(&fixture_path);
        assert_eq!(rows.len(), 2, "expected 2 rows in sample_queue.jsonl");

        for row in &rows {
            let id = s(row, "id");
            assert!(valid(id), "fixture id `{id}` must be valid");
            assert!(!excluded(id), "fixture id `{id}` must not be excluded");

            let stmt = s(row, "statement");
            assert!(
                stmt.contains("theorem "),
                "fixture statement for `{id}` must declare a theorem"
            );
            assert!(
                !stmt.contains("sorry") && !stmt.contains("admit") && !stmt.contains("axiom"),
                "fixture statement for `{id}` must not contain forbidden tokens"
            );

            let pts = row["points"]
                .as_f64()
                .ok_or_else(|| anyhow::anyhow!("fixture `{id}` missing numeric `points`"))?;
            assert!(pts > 0.0, "fixture `{id}` must have positive points");
            assert_eq!(s(row, "source"), "fixture");
        }

        assert_eq!(s(&rows[0], "id"), "fixture-prob-1");
        assert_eq!(rows[0]["points"].as_f64(), Some(46.0));
        assert_eq!(s(&rows[1], "id"), "fixture-prob-2");
        assert_eq!(rows[1]["points"].as_f64(), Some(20.0));

        let unique_ids: HashSet<&str> = rows.iter().map(|r| s(r, "id")).collect();
        assert_eq!(unique_ids.len(), rows.len());

        let tmp = tempfile::tempdir()?;
        let copy_path = tmp.path().join("sample_queue_copy.jsonl");
        write_jsonl(&copy_path, &rows)?;
        assert_eq!(read_jsonl(&copy_path), rows);

        Ok(())
    }
}
