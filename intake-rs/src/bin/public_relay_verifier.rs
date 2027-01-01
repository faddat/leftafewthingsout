use anyhow::Result;
use clap::Parser;
use lts_intake::{client, s};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:7420")]
    endpoint: String,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../queues/live_hot_cycle8.jsonl"))]
    queue: PathBuf,
    #[arg(long)]
    once: bool,
    #[arg(long, default_value_t = 20)]
    interval: u64,
    #[arg(long)]
    dry: bool,
    #[arg(long, conflicts_with = "dry")]
    execute: bool,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../runs/public_relay"))]
    state_dir: PathBuf,
}
fn call(
    c: &reqwest::blocking::Client,
    e: &str,
    secret: &str,
    path: &str,
    payload: Option<Value>,
) -> Result<Value> {
    let r = if let Some(v) = payload {
        c.post(format!("{e}{path}")).json(&v)
    } else {
        c.get(format!("{e}{path}"))
    };
    Ok(r.header("X-Coordinator-Secret", secret)
        .timeout(Duration::from_secs(30))
        .send()?
        .error_for_status()?
        .json()?)
}
fn verify(
    c: &reqwest::blocking::Client,
    e: &str,
    secret: &str,
    state: &std::path::Path,
) -> Result<()> {
    let r = call(
        c,
        e,
        secret,
        "/public/submissions?status=queued_for_verify&include_code=1",
        None,
    )?;
    for sub in r["submissions"].as_array().into_iter().flatten() {
        let sid = s(sub, "submission_id");
        anyhow::ensure!(lts_intake::valid(sid), "Invalid submission identifier");
        let journal = state.join(format!("{sid}.json"));
        if journal.exists() {
            let prior: Value = serde_json::from_slice(&fs::read(&journal)?)?;
            anyhow::ensure!(
                prior["status"] != "in_progress",
                "Ambiguous prior verification for {sid}; reconcile journal before retrying"
            );
            call(c, e, secret, "/public/settle", Some(prior))?;
            continue;
        }
        let mut tmp = tempfile::Builder::new()
            .prefix("pub_")
            .suffix(".lean")
            .tempfile()?;
        tmp.write_all(s(sub, "lean_code").as_bytes())?;
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let checker = env::var("LTS_REMOTE_CHECK").unwrap_or(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../receipts-rs/target/release/remote_check_and_submit"
            )
            .into(),
        );
        let path = sub["repo_path"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(format!("proofs/{}.lean", s(sub, "problem_id")));
        lts_intake::durable_json(
            &journal,
            &json!({"submission_id":sid,"status":"in_progress"}),
        )?;
        let mut child = Command::new(checker)
            .arg(path)
            .arg(tmp.path())
            .stdout(Stdio::from(stdout.try_clone()?))
            .stderr(Stdio::from(stderr.try_clone()?))
            .spawn()?;
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if start.elapsed() > Duration::from_secs(620) {
                child.kill()?;
                child.wait()?;
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        use std::io::{Read, Seek, SeekFrom};
        let mut combined = String::new();
        for mut f in [stdout, stderr] {
            f.seek(SeekFrom::Start(0))?;
            f.read_to_string(&mut combined)?;
            combined.push('\n');
        }
        if status.is_none() {
            anyhow::bail!(
                "Verification timed out for {sid}; retained intent journal for reconciliation"
            );
        }
        let payload = if status.is_some_and(|s| s.success()) {
            let seq = regex::Regex::new(r#""seq"\s*:\s*(\d+)"#)?
                .captures(&combined)
                .and_then(|c| c[1].parse::<u64>().ok());
            anyhow::ensure!(seq.is_some(), "Checker returned success without a receipt sequence for {sid}; reconciliation required");
            json!({"submission_id":sub["submission_id"],"status":"verified_submitted","liquid_points":sub.get("estimated_liquid_points").unwrap_or(&json!(46)),"lts_receipt_seq":seq,"feedback":"Verified in Lean 4.33.1 and relayed to lefttosolve.com/api/submit."})
        } else {
            anyhow::bail!("Checker failed for {sid}; retained intent journal for reconciliation rather than assuming no submission occurred");
        };
        lts_intake::durable_json(&journal, &payload)?;
        call(c, e, secret, "/public/settle", Some(payload))?;
        println!(
            "[SETTLED] {} ({})",
            s(sub, "submission_id"),
            s(sub, "problem_id")
        );
    }
    Ok(())
}
fn run() -> Result<()> {
    let a = Args::parse();
    if a.dry || !a.execute {
        println!("Preview only: --execute is required to sync, verify, sign, submit or settle public proofs.");
        return Ok(());
    }
    fs::create_dir_all(&a.state_dir)?;
    let _lock = lts_intake::exclusive_lock(&a.state_dir.join("relay.lock"))?;
    let c = client()?;
    let e = a.endpoint.trim_end_matches('/');
    let secret = match env::var("IROH_COORDINATOR_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        Some(s) => s,
        None => fs::read_to_string(
            PathBuf::from(env::var("HOME")?)
                .join(".config/leftafewthingsout/coordinator_secret.txt"),
        )?,
    };
    let secret = secret.trim();
    if a.queue.exists() {
        let items: Vec<Value> = fs::read_to_string(a.queue)?
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let resp = call(
            &c,
            e,
            secret,
            "/public/queue/sync",
            Some(json!({"problems":items})),
        )?;
        println!("[PUBLIC_RELAY] Synced {} roots", resp["synced"]);
    }
    loop {
        verify(&c, e, secret, &a.state_dir)?;
        if a.once {
            break;
        }
        std::thread::sleep(Duration::from_secs(a.interval));
    }
    Ok(())
}
fn main() {
    lts_intake::entry(run)
}
