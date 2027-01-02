//! Deterministic reuse intake; defaults to an offline, read-only plan.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{Context, Result};
use clap::Parser;
use fs2::FileExt;
use serde_json::{json, Value as V};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
#[derive(Parser)]
#[command(
    about = "Reuse scout proofs through the site-only Rust receipt pipeline; read-only dry-run by default"
)]
struct Args {
    #[arg(long, conflicts_with = "apply")]
    dry: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long = "clone")]
    clone_dir: Option<PathBuf>,
    #[arg(long = "max", default_value_t = 2)]
    max: usize,
    #[arg(long)]
    watch: bool,
    #[arg(long)]
    feed: Vec<PathBuf>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long, default_value = "https://wiki.lefttosolve.com")]
    wiki: String,
    #[arg(long, default_value = "rust-reuse-pipeline")]
    agent: String,
    #[arg(long)]
    submit_bin: Option<PathBuf>,
    #[arg(long, default_value_t = 900)]
    timeout: u64,
}
fn s<'a>(v: &'a V, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
fn tail(s: &str, n: usize) -> String {
    s.chars()
        .rev()
        .take(n)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}
fn append(p: &Path, s: &str) -> Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(p)?;
    writeln!(f, "{s}")?;
    Ok(())
}
fn done(dir: &Path) -> BTreeSet<u64> {
    fs::read_to_string(dir.join("pipeline.tsv"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let parts: Vec<_> = l.split('\t').collect();
            if parts.len() >= 4 && ["submitted", "skipped_solved", "triage"].contains(&parts[3]) {
                parts[1].parse().ok()
            } else {
                None
            }
        })
        .collect()
}
fn candidates(feeds: &[PathBuf], done: &BTreeSet<u64>) -> Vec<V> {
    let mut rows = BTreeMap::new();
    for feed in feeds {
        let Ok(text) = fs::read_to_string(feed) else {
            continue;
        };
        for l in text.lines() {
            let Ok(v) = serde_json::from_str::<V>(l) else {
                continue;
            };
            let Some(id) = v["openId"].as_u64().filter(|id| *id > 0) else {
                continue;
            };
            let claim = &v["claim"];
            let claimed = !(claim.is_null() || claim == false || claim == "" || claim == 0);
            if s(&v, "source") == "reuse" && !claimed && !done.contains(&id) {
                rows.insert(id, v);
            }
        }
    }
    let mut rows: Vec<_> = rows.into_values().collect();
    rows.sort_by(|a, b| {
        a["stmtLen"]
            .as_f64()
            .unwrap_or(999.)
            .total_cmp(&b["stmtLen"].as_f64().unwrap_or(999.))
            .then(
                b["worth"]
                    .as_f64()
                    .unwrap_or(0.)
                    .total_cmp(&a["worth"].as_f64().unwrap_or(0.)),
            )
    });
    rows
}
struct State {
    dir: PathBuf,
    started: Instant,
    counts: V,
}
impl State {
    fn inc(&mut self, k: &str) {
        self.counts[k] = json!(self.counts[k].as_u64().unwrap_or(0) + 1);
    }
    fn log(&self, msg: &str) {
        let line = format!("{} {msg}", now());
        println!("{line}");
        let _ = append(&self.dir.join("pipeline.log"), &line);
    }
    fn ledger(&self, c: &V, action: &str, detail: &str) -> Result<()> {
        let detail = detail
            .chars()
            .take(300)
            .collect::<String>()
            .replace(['\n', '\r', '\t'], " ");
        append(
            &self.dir.join("pipeline.tsv"),
            &format!(
                "{}\t{}\t{}\t{action}\t{detail}",
                now(),
                c["openId"],
                s(c, "node")
            ),
        )
    }
    fn status(&self, stage: &str, id: Option<u64>) -> Result<()> {
        let hours = self.started.elapsed().as_secs_f64() / 3600.;
        let value = json!({"ts":now(),"stage":stage,"openId":id,"counts":self.counts,"uptime_h":hours,"submitted_per_h":self.counts["submitted"].as_f64().unwrap_or(0.)/hours.max(1e-9)});
        fs::write(
            self.dir.join("pipeline-status.json"),
            serde_json::to_string(&value)?,
        )?;
        Ok(())
    }
    fn triage(&mut self, c: &V, stage: &str, error: &str) -> Result<()> {
        append(&self.dir.join("triage-queue.jsonl"),&json!({"ts":now(),"openId":c["openId"],"node":c["node"],"target":c["target"],"stage":stage,"error":tail(error,1200)}).to_string())?;
        self.inc("failed");
        self.ledger(c, "triage", error)?;
        self.log(&format!(
            "TRIAGE {} {stage}: {}",
            c["openId"],
            tail(error, 160)
        ));
        Ok(())
    }
}
fn post(client: &reqwest::blocking::Client, url: &str, payload: &V) -> Result<V> {
    let response = client.post(url).json(payload).send()?.error_for_status()?;
    let text = response.text()?;
    if text.trim().is_empty() {
        Ok(json!({}))
    } else {
        Ok(serde_json::from_str(&text)?)
    }
}
struct Lease {
    client: reqwest::blocking::Client,
    wiki: String,
    lease: V,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Lease {
    fn new(client: &reqwest::blocking::Client, wiki: &str, lease: V) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let end = stop.clone();
        let c = client.clone();
        let w = wiki.to_owned();
        let l = lease.clone();
        let worker = thread::spawn(move || {
            let mut elapsed = 0;
            while !end.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(1));
                elapsed += 1;
                if elapsed >= 180 {
                    if let Err(e) = post(&c, &format!("{w}/api/beat"), &json!({"lease":l})) {
                        eprintln!("wiki beat failed: {e}");
                    }
                    elapsed = 0;
                }
            }
        });
        Self {
            client: client.clone(),
            wiki: wiki.into(),
            lease,
            stop,
            worker: Some(worker),
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        if let Err(e) = post(
            &self.client,
            &format!("{}/api/release", self.wiki),
            &json!({"lease":self.lease}),
        ) {
            eprintln!("wiki release failed: {e}");
        }
    }
}
fn submit(args: &Args, repo: &Path, target: &str, file: &Path) -> Result<String> {
    let binary = args
        .submit_bin
        .clone()
        .or_else(|| std::env::var_os("LTS_CHECK_AND_SUBMIT_BIN").map(PathBuf::from))
        .unwrap_or_else(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .map(|p| p.join("receipts-rs/target"))
                .unwrap_or_else(|| PathBuf::from("receipts-rs/target"));
            let release = dir.join("release/check_and_submit");
            if release.is_file() {
                release
            } else {
                dir.join("debug/check_and_submit")
            }
        });
    anyhow::ensure!(
        binary.is_file(),
        "missing Rust receipt helper: {}",
        binary.display()
    );
    let binary = binary.canonicalize()?;
    let file = file.canonicalize()?;
    let mut command = Command::new(binary);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .args([target])
        .arg(&file)
        .current_dir(repo)
        .env("OMA_REPO", repo)
        .env("OMA_SUBMIT", "site")
        .env("OMA_BATCH_MAX", "1")
        .env("OMA_AGENT", &args.agent)
        .env("LEAN_NUM_THREADS", "2")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().context("missing child stdout pipe")?;
    let stderr = child.stderr.take().context("missing child stderr pipe")?;
    let read = |mut p: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut b = String::new();
            p.read_to_string(&mut b).map(|_| b)
        })
    };
    let out = read(Box::new(stdout));
    let err = read(Box::new(stderr));
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let out_text = out
                .join()
                .map_err(|_| anyhow::anyhow!("stdout reader thread panicked"))??;
            let err_text = err
                .join()
                .map_err(|_| anyhow::anyhow!("stderr reader thread panicked"))??;
            let output = format!("{out_text}\n{err_text}");
            anyhow::ensure!(
                status.success(),
                "receipt helper failed: {}",
                tail(&output, 2000)
            );
            let receipt = lts_prover::confirmed_receipt(target, &file).context(
                "helper exited without durable receipt matching target and proof SHA256",
            )?;
            return Ok(receipt.1);
        }
        if start.elapsed() >= Duration::from_secs(args.timeout) {
            #[cfg(unix)]
            if let Ok(pgid) = i32::try_from(child.id()) {
                if pgid > 0 {
                    // SAFETY: `command.process_group(0)` placed the child in its own process
                    // group with PGID == child PID (`pgid > 0`); `-pgid` kills only that group.
                    unsafe {
                        libc::kill(-pgid, libc::SIGKILL);
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "receipt helper timed out after {}s; inspect receipt queue before retrying",
                args.timeout
            );
        }
        thread::sleep(Duration::from_millis(200));
    }
}
fn process(
    args: &Args,
    client: &reqwest::blocking::Client,
    repo: &Path,
    state: &mut State,
    c: &V,
) -> Result<()> {
    let id = c["openId"].as_u64().context("missing openId")?;
    let target = s(c, "target");
    let relative = Path::new(target);
    anyhow::ensure!(
        target.starts_with("proofs/")
            && target.ends_with(".lean")
            && !relative.is_absolute()
            && relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "unsafe proof target {target}"
    );
    state.status("claim", Some(id))?;
    let claim_id = format!(
        "rust-{}-{}-{}",
        std::process::id(),
        id,
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let resp = client
        .post(format!(
            "{}/api/reuse/{id}/claim",
            args.wiki.trim_end_matches('/')
        ))
        .json(&json!({"agent":args.agent,"claim_id":claim_id}))
        .send()?;
    if resp.status().as_u16() == 409 {
        state.inc("skipped");
        state.ledger(c, "skipped_claimed", "")?;
        return Ok(());
    }
    let claim: V = resp.error_for_status()?.json()?;
    anyhow::ensure!(
        !claim["lease"].is_null() && claim["lease"] != "",
        "claim response has no lease"
    );
    let lease = Lease::new(
        client,
        args.wiki.trim_end_matches('/'),
        claim["lease"].clone(),
    );
    state.inc("claimed");
    state.log(&format!("claimed {id} {}", s(c, "node")));
    state.status("proof", Some(id))?;
    let proof: V = client
        .get(format!(
            "{}/api/reuse/{id}/proof",
            args.wiki.trim_end_matches('/')
        ))
        .send()?
        .error_for_status()?
        .json()?;
    let text = ["proof", "text", "content"]
        .iter()
        .find_map(|k| proof[*k].as_str().filter(|s| !s.is_empty()))
        .context("proof response has no proof text")?;
    let pending = state.dir.join("proofs");
    fs::create_dir_all(&pending)?;
    let file = pending.join(format!("reuse-{id}.lean"));
    fs::write(&file, format!("{}\n", text.trim_end_matches('\n')))?;
    state.status("submit", Some(id))?;
    let receipt = submit(args, repo, target, &file)?;
    state.inc("submitted");
    state.ledger(c, "submitted", &receipt)?;
    if let Err(e) = post(
        client,
        &format!(
            "{}/api/reuse/{id}/submitted",
            args.wiki.trim_end_matches('/')
        ),
        &json!({"lease":lease.lease}),
    ) {
        state.log(&format!("submitted-mark fail {id}: {e}"));
    }
    state.log(&format!("SUBMITTED {id} {}", s(c, "node")));
    Ok(())
}
fn main() -> Result<()> {
    let mut args = Args::parse();
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME unset")?);
    let state_dir = args
        .state_dir
        .clone()
        .unwrap_or_else(|| home.join("lts/autopilot"));
    let repo = args
        .clone_dir
        .clone()
        .unwrap_or_else(|| home.join("lts/workers/w02"));
    if args.feed.is_empty() {
        args.feed = vec![
            home.join("lts/fleet32/fruit-s00.jsonl"),
            home.join("lts/fleet32/fruit-s01.jsonl"),
        ];
    }
    let mut processed = done(&state_dir);
    if !args.apply {
        let rows = candidates(&args.feed, &processed);
        for c in rows
            .iter()
            .take(if args.max == 0 { usize::MAX } else { args.max })
        {
            println!(
                "{}",
                json!({"dry_run":true,"openId":c["openId"],"node":c["node"],"target":c["target"],"worth":c["worth"],"action":"claim, fetch proof, verify and submit through site receipt helper"})
            );
        }
        eprintln!("Dry run: {} available candidate(s); no network requests, claims, checks, submissions or file writes. Use --apply to execute.",rows.len());
        return Ok(());
    }
    let url = reqwest::Url::parse(&args.wiki)?;
    anyhow::ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("wiki.lefttosolve.com")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "live claims must use https://wiki.lefttosolve.com"
    );
    let repo = repo.canonicalize().context("clone directory missing")?;
    fs::create_dir_all(&state_dir)?;
    let mut lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(state_dir.join("pipeline.lock"))?;
    if lock.try_lock_exclusive().is_err() {
        println!("another pipeline holds the lock; exiting");
        return Ok(());
    }
    lock.set_len(0)?;
    writeln!(lock, "{}", std::process::id())?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()?;
    let mut state = State {
        dir: state_dir,
        started: Instant::now(),
        counts: json!({"claimed":0,"submitted":0,"failed":0,"skipped":0,"dry_checked":0}),
    };
    state.log(&format!(
        "pipeline start apply=true clone={}",
        repo.display()
    ));
    let mut attempted = 0;
    loop {
        if args.max > 0 && attempted >= args.max {
            break;
        }
        let rows = candidates(&args.feed, &processed);
        if rows.is_empty() {
            state.status("idle_feed_empty", None)?;
            if !args.watch {
                break;
            }
            thread::sleep(Duration::from_secs(60));
            processed.extend(done(&state.dir));
            continue;
        }
        let cand = &rows[0];
        attempted += 1;
        let Some(id) = cand["openId"].as_u64() else {
            state.triage(cand, "process", "missing openId")?;
            continue;
        };
        if let Err(e) = process(&args, &client, &repo, &mut state, cand) {
            state.triage(cand, "process", &format!("{e:#}"))?;
        }
        processed.insert(id);
        if args.watch {
            thread::sleep(Duration::from_secs(2));
        }
    }
    state.status("complete", None)?;
    Ok(())
}
