#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::Result;
use clap::Parser;
use lts_intake::{client, s};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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
    #[arg(long)]
    receipts_dir: Option<PathBuf>,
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
    receipts: &std::path::Path,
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
        let pid = s(sub, "problem_id");
        anyhow::ensure!(lts_intake::valid(pid), "Invalid problem identifier");
        let path = format!("proofs/{pid}.lean");
        anyhow::ensure!(
            sub.get("repo_path")
                .is_none_or(|v| v.as_str() == Some(&path)),
            "Submission path must match its problem ID"
        );
        let code = sub["lean_code"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing proof code"))?;
        let hash: String = Sha256::digest(code.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let journal = state.join(format!("{sid}.json"));
        if journal.exists() {
            let mut prior: Value = serde_json::from_slice(&fs::read(&journal)?)?;
            anyhow::ensure!(
                prior["phase"] != "settlement_in_progress",
                "Ambiguous settlement for {sid}; reconcile hub ledger before retrying"
            );
            anyhow::ensure!(
                prior["status"] != "in_progress",
                "Ambiguous prior verification for {sid}; reconcile journal before retrying"
            );
            anyhow::ensure!(
                prior["version"] == 1
                    && prior["endpoint"] == e
                    && prior["repo_path"] == path
                    && prior["sha256"] == hash,
                "Journal does not match the current submission; reconciliation required"
            );
            let row = prior["receipt"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing journal receipt"))?;
            let seq = validated_receipt(row, &path, &hash)
                .ok_or_else(|| anyhow::anyhow!("Invalid journal receipt"))?;
            anyhow::ensure!(
                fs::read_to_string(receipts.join("receipts.tsv"))?
                    .lines()
                    .any(|l| l == row),
                "Journal receipt no longer exists in local archive"
            );
            if prior["phase"] == "awaiting_credit_evidence" {
                anyhow::ensure!(
                    prior["submission_id"] == sid && prior["lts_receipt_seq"] == seq,
                    "Pending journal identity mismatch"
                );
            } else {
                let payload = &prior["payload"];
                anyhow::ensure!(
                    payload["submission_id"] == sid
                        && payload["status"] == "verified_submitted"
                        && payload["lts_receipt_seq"] == seq,
                    "Invalid legacy journal"
                );
                anyhow::ensure!(
                    prior["phase"] == "result_ready" || prior["phase"] == "settled",
                    "Unknown journal phase; reconcile manually"
                );
                if prior["phase"] == "settled" {
                    println!(
                        "[SKIP PREVIOUSLY SETTLED] {sid}; no submission or settlement repeated"
                    );
                    continue;
                }
                prior["phase"] = json!("awaiting_credit_evidence");
                prior["submission_id"] = json!(sid);
                prior["lts_receipt_seq"] = json!(seq);
                prior
                    .as_object_mut()
                    .ok_or_else(|| anyhow::anyhow!("Journal {sid} is not a JSON object"))?
                    .remove("payload");
                lts_intake::durable_json(&journal, &prior)?;
            }
            pending_guidance(sid, &journal);
            continue;
        }
        let mut tmp = tempfile::Builder::new()
            .prefix("pub_")
            .suffix(".lean")
            .tempfile()?;
        tmp.write_all(code.as_bytes())?;
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let checker = env::var("LTS_REMOTE_CHECK").unwrap_or(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../receipts-rs/target/release/remote_check_and_submit"
            )
            .into(),
        );
        let receipt_path = receipts.join("receipts.tsv");
        let receipt_offset = fs::metadata(&receipt_path).map(|m| m.len()).unwrap_or(0);
        lts_intake::durable_json(
            &journal,
            &json!({"submission_id":sid,"status":"in_progress"}),
        )?;
        let mut child = Command::new(checker)
            .arg(&path)
            .arg(tmp.path())
            .env("LTS_RECEIPTS_DIR", receipts)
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
        if status.is_none() {
            anyhow::bail!(
                "Verification timed out for {sid}; retained intent journal for reconciliation"
            );
        }
        if !status.is_some_and(|s| s.success()) {
            anyhow::bail!("Checker failed for {sid}; retained intent journal for reconciliation rather than assuming no submission occurred");
        }
        let archive = fs::read(&receipt_path)?;
        let tail = archive
            .get(receipt_offset as usize..)
            .ok_or_else(|| anyhow::anyhow!("Receipt archive was truncated"))?;
        let text = std::str::from_utf8(tail)?;
        let matches: Vec<_> = text
            .lines()
            .filter_map(|row| validated_receipt(row, &path, &hash).map(|seq| (row, seq)))
            .collect();
        anyhow::ensure!(
            matches.len() == 1,
            "Expected one new live receipt for this exact proof; found {}. Reconciliation required",
            matches.len()
        );
        let (row, seq) = matches[0];
        let envelope = json!({"version":1,"endpoint":e,"submission_id":sid,"repo_path":path,"sha256":hash,"receipt":row,"lts_receipt_seq":seq,"phase":"awaiting_credit_evidence","guidance":"Retain this journal. Obtain authoritative upstream awarded-credit evidence bound to receipt sequence, proof path/hash and credited owner. A submission receipt is not awarded liquid credit. Do not resubmit or settle using queue estimates."});
        lts_intake::durable_json(&journal, &envelope)?;
        pending_guidance(sid, &journal);
    }
    Ok(())
}
fn pending_guidance(sid: &str, journal: &std::path::Path) {
    println!("[AWAITING CREDIT EVIDENCE] {sid}: receipt archived at {}. Retain this journal; no resubmission or settlement will occur on revisits. Obtain authoritative upstream awarded-credit evidence bound to receipt sequence, proof path/hash and credited owner. Queue estimates are not earned points.", journal.display());
}
fn validated_receipt(row: &str, path: &str, hash: &str) -> Option<u64> {
    let fields: Vec<_> = row.split('\t').collect();
    if fields.len() != 8
        || fields[2] != "live"
        || fields[4] != path
        || fields[5] != hash
        || fields[6] != "receipt"
    {
        return None;
    }
    fields[7].parse::<u64>().ok().filter(|seq| *seq > 0)
}
fn run() -> Result<()> {
    let a = Args::parse();
    if a.dry || !a.execute {
        println!("Preview only: --execute is required to sync, verify, sign or submit public proofs. Receipts are archived awaiting credit evidence; this relay never settles credit.");
        return Ok(());
    }
    fs::create_dir_all(&a.state_dir)?;
    let _lock = lts_intake::exclusive_lock(&a.state_dir.join("relay.lock"))?;
    let receipts = a
        .receipts_dir
        .clone()
        .or_else(|| env::var_os("LTS_RECEIPTS_DIR").map(PathBuf::from))
        .unwrap_or_else(|| {
            env::var_os("LTS_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")))
                .join("lts_receipts")
        });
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
        verify(&c, e, secret, &a.state_dir, &receipts)?;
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
