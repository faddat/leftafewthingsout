mod catalog;
use anyhow::Result;
use clap::Parser;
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
    time::{Duration, Instant},
};
pub const RAW: &str = "https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main";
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
fn excluded(id: &str) -> bool {
    ["Erdos128", "erdos_128", "Erdos697"]
        .iter()
        .any(|x| id.contains(x))
        || !valid(id)
}
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned()
}
#[derive(Parser)]
pub struct HarvestArgs {
    #[arg(long,default_value_os_t=root().parent().unwrap().join("oma_live"))]
    pub oma_dir: PathBuf,
    #[arg(long,default_value_os_t=root())]
    pub out_dir: PathBuf,
    #[arg(long,default_value_os_t=root().parent().unwrap().join("lts_receipts/receipts.tsv"))]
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
fn read_jsonl(p: &Path) -> Vec<Value> {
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
fn statement(c: &Client, a: &HarvestArgs, id: &str, fresh: bool) -> Option<String> {
    if !valid(id) {
        return None;
    }
    let r = c
        .head(format!("{RAW}/proofs/{id}.lean"))
        .timeout(Duration::from_secs(8))
        .send()
        .ok()?;
    if r.status().as_u16() != 404 {
        return None;
    }
    let p = a.oma_dir.join("statements").join(format!("{id}.lean"));
    if !fresh {
        if let Ok(t) = fs::read_to_string(&p) {
            if t.len() > 20 {
                return Some(t);
            }
        }
    }
    let t = c
        .get(format!("{RAW}/statements/{id}.lean"))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .ok()?;
    fs::write(p, &t).ok()?;
    Some(t)
}
fn compact(id: &str, pts: i64, t: &str) -> Option<Value> {
    let idx = t.find("theorem main")?;
    if Regex::new(r"\b(sorry|admit|axiom)\b")
        .unwrap()
        .is_match(&t[..idx])
    {
        return None;
    }
    let lines = t
        .lines()
        .filter(|l| {
            !l.trim().is_empty() && !l.trim().starts_with("--") && !l.trim().starts_with("/-")
        })
        .count();
    let defs = Regex::new(r"(?m)^\s*(?:def|noncomputable def|structure|class|inductive|abbrev)\b")
        .unwrap()
        .find_iter(&t[..idx])
        .count();
    let mut bonus = if Regex::new(r"-c[2-9]$").unwrap().is_match(id) {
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
    Some(
        json!({"id":id,"liquid_points":pts,"code_lines":lines,"custom_defs":defs,"score":pts as f64+bonus-lines.saturating_sub(18) as f64*1.2-defs as f64*6.0}),
    )
}
fn mo(id: &str) -> bool {
    ["mo-", "mse-", "arxiv-"].iter().any(|p| id.starts_with(p))
}
pub fn harvest_latest() -> Result<()> {
    let a = HarvestArgs::parse();
    let c = client()?;
    fs::create_dir_all(a.oma_dir.join("statements"))?;
    let done = receipt_ids(&a);
    let commits=github(&c,&format!("https://api.github.com/repos/lefttosolve2/open-math-agents/commits?path=statements&per_page={}",a.commits))?;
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
                    if !done.contains(id) && !excluded(id) {
                        ids.entry(id.to_owned())
                            .or_insert(co["commit"]["committer"]["date"].clone());
                    }
                }
            }
        }
    }
    let mut rows:Vec<_>=ids.par_iter().filter_map(|(id,date)|{let t=statement(&c,&a,id,true)?;compact(id,46,&t)?;Some(json!({"id":id,"commit_date":date,"code_lines":t.lines().filter(|l|!l.trim().is_empty()&&!l.trim().starts_with("--")).count(),"liquid_points":46}))}).collect();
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
    let mut local = read_jsonl(&a.out_dir.join("queues/live_liquid_roots.jsonl"));
    local.retain(|r| {
        let id = s(r, "id");
        mo(id)
            && !excluded(id)
            && !done.contains(id)
            && !ids.contains_key(id)
            && (25..=75).contains(&num(r, "liquid_points", num(r, "points", 40)))
    });
    local.sort_by_key(|r| {
        let id = s(r, "id");
        std::cmp::Reverse((
            id.starts_with("mse-5"),
            id.starts_with("mo-5"),
            id.starts_with("mse-4"),
            id.starts_with("mo-4"),
            num(r, "liquid_points", 40),
        ))
    });
    for r in local.into_iter().take(300) {
        ids.insert(
            s(&r, "id").into(),
            num(&r, "liquid_points", num(&r, "points", 40)),
        );
    }
    let mut rows: Vec<_> = ids
        .par_iter()
        .filter_map(|(id, pts)| compact(id, *pts, &statement(&c, &a, id, false)?))
        .collect();
    rows.sort_by(|a, b| {
        b["score"]
            .as_f64()
            .partial_cmp(&a["score"].as_f64())
            .unwrap()
            .then(num(a, "code_lines", 0).cmp(&num(b, "code_lines", 0)))
            .then(num(b, "liquid_points", 0).cmp(&num(a, "liquid_points", 0)))
    });
    let p = a.out_dir.join("queues/live_fresh_mo_mse_arxiv.jsonl");
    write_jsonl(&p, &rows)?;
    println!("Wrote {} ranked roots to {}", rows.len(), p.display());
    Ok(())
}
fn watcher_score(it: &Value, t: &str) -> Option<Value> {
    if !t.contains("sorry") && !t.contains("theorem main") {
        return None;
    }
    let pre = t
        .split("theorem main")
        .next()
        .filter(|_| t.contains("theorem main"))
        .unwrap_or("");
    if Regex::new(r"\bsorry\b").unwrap().is_match(pre) || t.chars().count() > 12000 {
        return None;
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
    let defs = Regex::new(r"(?m)^(?:noncomputable\s+)?(?:def|structure|inductive|abbrev)\s+")
        .unwrap()
        .find_iter(t)
        .count();
    let concrete =
        Regex::new(r"\b(?:ℕ|ℤ|Nat\.Prime|Finset|Fin\s+\d|Polynomial|Matrix|SimpleGraph)\b")
            .unwrap()
            .is_match(t);
    let heavy=Regex::new("RiemannZeta|ModularForm|EllipticCurve|Sheaf|Scheme|DerivedCategory|Cohomology|Manifold|NavierStokes").unwrap().is_match(t);
    let recent = it["is_recent_commit"] == true;
    let agents = num(it, "liveAgents", 0);
    let ev = pts as f64
        * if recent { 1.6 } else { 1.0 }
        * if agents == 0 { 1.25 } else { 0.7 }
        * if concrete { 1.25 } else { 1.0 }
        * if heavy { 0.55 } else { 1.0 }
        / (1.0 + sz as f64 / 4500.0 + 0.12 * defs as f64);
    Some(
        json!({"id":id,"repo_path":format!("proofs/{id}.lean"),"target_type":"root","liquid_points":pts,"difficulty":num(it,"difficulty",55),"kind":it.get("kind").unwrap_or(&json!("open")),"liveAgents":agents,"is_recent_commit":recent,"discovery":s(it,"discovery"),"statement_bytes":sz,"n_defs":defs,"concrete_nat_int":concrete,"has_quantifier":t.contains(['∀','∃']),"ev_score":(ev*1000.0).round()/1000.0,"title":s(it,"title").chars().take(120).collect::<String>()}),
    )
}
pub fn live_watch() -> Result<()> {
    let a = HarvestArgs::parse();
    let c = client()?;
    let start = Instant::now();
    fs::create_dir_all(a.oma_dir.join("statements"))?;
    let mut done = receipt_ids(&a);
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
            let Ok(v)=get(&c,&format!("https://lefttosolve.com/api/problems?q={q}&unsolved=1&limit=200&offset={offset}"))else{break};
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
        let Ok(v)=github(&c,&format!("https://api.github.com/repos/lefttosolve2/open-math-agents/commits?path=statements&per_page=100&page={page}"))else{break};
        for co in v.as_array().into_iter().flatten() {
            let msg = s(&co["commit"], "message");
            for cap in re.captures_iter(msg) {
                let id = &cap[1];
                if !excluded(id) {
                    ids.entry(id.into()).or_insert(json!({"id":id,"title":msg.chars().take(100).collect::<String>(),"difficulty":55,"kind":"open","liveAgents":0,"discovery":"gh_commits_statements"}))["is_recent_commit"]=json!(true);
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
        .filter(|(id, _)| !done.contains(id) && !twin_done.contains(id))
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
    let fetched = std::sync::atomic::AtomicUsize::new(0);
    let mut rows: Vec<_> = candidates
        .par_iter()
        .take(a.max_fetch)
        .filter_map(|it| {
            let t = statement(&c, &a, s(it, "id"), false)?;
            fetched.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            watcher_score(it, &t)
        })
        .collect();
    rows.sort_by(|a, b| {
        b["ev_score"]
            .as_f64()
            .partial_cmp(&a["ev_score"].as_f64())
            .unwrap()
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
    let stats = json!({"timestamp":chrono::Utc::now().to_rfc3339(),"elapsed_sec":start.elapsed().as_secs_f64(),"raw_harvested":raw,"open_after_dedupe":open,"statements_fetched":fetched.load(std::sync::atomic::Ordering::Relaxed),"cpu_precheck_passed":rows.len(),"hot_mo_c2_count":mos.len(),"hot_oeis_c2_count":oeis.len(),"top_10":rows.iter().take(10).map(|r|json!({"id":r["id"],"pts":r["liquid_points"],"ev":r["ev_score"],"sz":r["statement_bytes"],"recent":r["is_recent_commit"]})).collect::<Vec<_>>()});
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
