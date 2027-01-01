//! Offline read-only comparison. Never calls the signing/submission library.
use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};
const HEADER: &str = "timestamp\tsubmission_id\tmode\tpr_number\tpath\tsha256\tstatus\treceipt_seq";
fn cell(v: &Value) -> Result<String> {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => bail!("non-scalar field"),
    };
    if s.contains(['\t', '\n', '\r']) {
        bail!("delimiter in scalar field")
    }
    Ok(s)
}
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|e| e == "json") {
            paths.push(entry.path())
        }
    }
    paths.sort();
    Ok(paths)
}
fn issue(out: &mut Vec<Value>, kind: &str, file: &Path, detail: impl Into<String>) {
    out.push(json!({"kind":kind,"file":file.display().to_string(),"detail":detail.into()}));
}
fn accepted(status: &str) -> bool {
    [
        "receipt",
        "already_received",
        "identical_to_an_earlier_receipt",
    ]
    .contains(&status)
}
fn expected(v: &Value, valid: &Regex, hash: &Regex) -> Result<Vec<String>> {
    if !v.is_object() {
        bail!("transaction is not an object")
    }
    let meta = v["files"].as_array().context("missing files metadata")?;
    let manifest = v["manifest"].as_str().context("missing manifest")?;
    if !v["signature"].is_string() {
        bail!("missing signature")
    }
    let mut by_path = BTreeMap::new();
    for i in meta {
        let path = i["path"].as_str().context("invalid metadata path")?;
        let sha = i["sha256"].as_str().context("missing digest")?;
        if !valid.is_match(path) || !hash.is_match(sha) {
            bail!("invalid metadata path or digest")
        };
        let pr = i["pr"].as_u64().context("invalid PR number")?;
        if by_path.insert(path, (sha, pr)).is_some() {
            bail!("duplicate metadata path")
        };
        let matching = manifest
            .lines()
            .filter(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                p.len() == 4 && p[0] == "file" && p[1] == path && p[3] == sha
            })
            .count();
        if matching != 1 {
            bail!("manifest and metadata disagree for {path}")
        }
    }
    let code = v["code"].as_u64().context("missing HTTP code")?;
    if code != 200 || v["response"]["ok"] != true {
        return Ok(vec![]);
    }
    let response = &v["response"];
    let ts = v["ts"].as_u64().context("invalid timestamp")?.to_string();
    let submission = cell(&response["submission"])?;
    let mode = cell(&response["mode"])?;
    if submission.is_empty() || mode.is_empty() {
        bail!("missing submission or mode")
    }
    let mut rows = vec![];
    let mut seen = BTreeSet::new();
    for (field, seq) in [("receipts", "seq"), ("rejected", "receipt")] {
        if !response[field].is_null() && !response[field].is_array() {
            bail!("invalid {field} list")
        };
        for r in response[field].as_array().into_iter().flatten() {
            let path = r["path"].as_str().context("invalid response path")?;
            let (digest, pr) = by_path
                .get(path)
                .context("response contains unsubmitted path")?;
            if !seen.insert(path) {
                bail!("duplicate response path")
            };
            let status = if field == "receipts" {
                "receipt".into()
            } else {
                cell(&r["reason"])?
            };
            if status.is_empty() {
                bail!("missing rejection reason")
            };
            let sequence = cell(&r[seq])?;
            if accepted(&status) && sequence.parse::<u64>().is_err() {
                bail!("accepted row lacks numeric receipt sequence")
            };
            rows.push(
                [
                    ts.clone(),
                    submission.clone(),
                    mode.clone(),
                    pr.to_string(),
                    path.into(),
                    digest.to_string(),
                    status,
                    sequence,
                ]
                .join("\t"),
            );
        }
    }
    Ok(rows)
}
fn audit(receipts: &Path, queue: &Path) -> Result<Value> {
    let valid = Regex::new(r"^(proofs|reductions|statements)/[A-Za-z0-9_.'-]+\.lean$")?;
    let hash = Regex::new(r"^[0-9a-f]{64}$")?;
    let mut issues = vec![];
    let mut notices = vec![];
    let ledger_path = receipts.join("receipts.tsv");
    let ledger_text = match fs::read_to_string(&ledger_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            issue(
                &mut issues,
                "missing_ledger",
                &ledger_path,
                "ledger is absent",
            );
            String::new()
        }
        Err(e) => return Err(e.into()),
    };
    let mut ledger = BTreeSet::new();
    let mut terminal = BTreeMap::new();
    let mut seqs: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (index, line) in ledger_text.lines().enumerate() {
        if index == 0 && line == HEADER {
            continue;
        }
        let p: Vec<_> = line.split('\t').collect();
        if p.len() != 8
            || !valid.is_match(p[4])
            || !hash.is_match(p[5])
            || p[0].parse::<u64>().is_err()
            || p[3].parse::<u64>().is_err()
        {
            issue(
                &mut issues,
                "malformed_ledger_row",
                &ledger_path,
                format!("line {}", index + 1),
            );
            continue;
        }
        if !ledger.insert(line.to_string()) {
            issue(
                &mut issues,
                "duplicate_ledger_row",
                &ledger_path,
                format!("line {}", index + 1),
            );
        }
        let key = (p[4].to_string(), p[5].to_string());
        terminal.insert(
            key.clone(),
            (p[2].to_string(), p[6].to_string(), p[7].to_string()),
        );
        if accepted(p[6]) {
            if p[7].parse::<u64>().is_err() {
                issue(
                    &mut issues,
                    "missing_sequence",
                    &ledger_path,
                    format!("line {}", index + 1),
                );
            } else if let Some(previous) = seqs.insert(p[7].into(), key.clone()) {
                if previous != key {
                    issue(
                        &mut issues,
                        "conflicting_sequence",
                        &ledger_path,
                        format!("sequence {} identifies different artifacts", p[7]),
                    );
                }
            }
        }
    }
    let tx_dir = receipts.join("transactions");
    let tx_files = if tx_dir.is_dir() {
        files(&tx_dir)?
    } else {
        notices.push(json!({"kind":"no_transactions","detail":"Legacy ledgers may predate transaction records; absent records do not prove no POST occurred."}));
        vec![]
    };
    let mut journal_rows = BTreeSet::new();
    let mut journal_terminal = BTreeSet::new();
    let mut transaction_count = 0;
    for path in tx_files {
        transaction_count += 1;
        let parsed = fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).map_err(Into::into));
        match parsed.and_then(|v| expected(&v, &valid, &hash)) {
            Ok(rows) => {
                for row in rows {
                    let p: Vec<_> = row.split('\t').collect();
                    journal_terminal.insert((p[4].to_string(), p[5].to_string()));
                    if !ledger.contains(&row) {
                        issue(
                            &mut issues,
                            "journal_row_missing_from_ledger",
                            &path,
                            format!(
                                "path={} digest={} status={} sequence={}",
                                p[4], p[5], p[6], p[7]
                            ),
                        );
                    }
                    if !journal_rows.insert(row) {
                        issue(
                            &mut issues,
                            "duplicate_transaction_row",
                            &path,
                            "same complete receipt row appears in multiple transaction records",
                        )
                    }
                }
            }
            Err(e) => issue(&mut issues, "invalid_transaction", &path, format!("{e:#}")),
        }
    }
    let legacy = ledger.difference(&journal_rows).count();
    if legacy > 0 {
        notices.push(json!({"kind":"ledger_rows_without_transaction","count":legacy,"detail":"May be legacy rows; provenance is not verified by this audit."}));
    }
    let queue_root = fs::canonicalize(queue)?;
    let tickets = files(queue)?;
    let ticket_count = tickets.len();
    let mut queue_pairs = BTreeSet::new();
    for ticket in tickets {
        let check = (|| -> Result<((String, String), String)> {
            let v: Value = serde_json::from_slice(&fs::read(&ticket)?)?;
            let target = v["repo_path"].as_str().context("missing repo_path")?;
            if !valid.is_match(target) {
                bail!("invalid repo_path")
            };
            let path = PathBuf::from(v["local_file"].as_str().context("missing local_file")?);
            if !path.is_absolute() {
                bail!("relative artifact path is ambiguous; recovery requires an absolute queue snapshot path")
            };
            let canonical = fs::canonicalize(path)?;
            if !canonical.starts_with(&queue_root) {
                bail!("artifact outside supplied queue directory was not read")
            };
            let digest = format!("{:x}", Sha256::digest(fs::read(canonical)?));
            Ok(((target.into(), digest), String::new()))
        })();
        match check {
            Err(e) => issue(
                &mut issues,
                "invalid_queue_ticket",
                &ticket,
                format!("{e:#}"),
            ),
            Ok((pair, _)) => {
                if !queue_pairs.insert(pair.clone()) {
                    issue(
                        &mut issues,
                        "duplicate_queue_artifact",
                        &ticket,
                        format!("path={}", pair.0),
                    );
                }
                if let Some((mode, status, seq)) = terminal.get(&pair) {
                    issue(&mut issues,"queued_terminal_artifact",&ticket,format!("path={} mode={} status={} sequence={}; reconcile before another sender drains it",pair.0,mode,status,seq));
                } else if journal_terminal.contains(&pair) {
                    issue(
                        &mut issues,
                        "queued_journal_artifact_without_ledger",
                        &ticket,
                        format!("path={}; repair and reconcile manually", pair.0),
                    );
                } else {
                    notices.push(json!({"kind":"unresolved_queue_ticket","file":ticket.display().to_string(),"path":pair.0,"detail":"No matching local terminal evidence; may be unsent or may have an unrecorded remote outcome."}));
                }
            }
        }
    }
    Ok(
        json!({"read_only":true,"network":false,"snapshot_consistency":"No locks acquired; stop writers or inspect a private stable copy.","transactions":transaction_count,"ledger_rows":ledger.len(),"queue_tickets":ticket_count,"issues":issues,"notices":notices,"limitations":["Does not authenticate signatures or site responses, confirm remote state, check leaderboard credit, or replay records.","Does not inspect raw_responses.jsonl or proof files outside the explicit queue directory.","Zero issues means only that the supplied local evidence passed these checks."]}),
    )
}
fn main() {
    let result = (|| -> Result<bool> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.iter().any(|a| a == "--help" || a == "-h") {
            println!("receipt_integrity_audit --receipts-dir <private-copy> --queue-dir <private-copy>\nRead-only offline JSON report to stdout; no signing, submission, lock files, or writes. Exit 0: no detected issues; 2: issues; 1: invalid arguments or unreadable inputs. Queue snapshot paths must resolve within --queue-dir.");
            return Ok(false);
        }
        let (mut receipts, mut queue) = (None, None);
        let mut i = 0;
        while i < args.len() {
            let val = args.get(i + 1).context("option requires a value")?;
            match args[i].as_str() {
                "--receipts-dir" => receipts = Some(PathBuf::from(val)),
                "--queue-dir" => queue = Some(PathBuf::from(val)),
                _ => bail!("unknown option {}", args[i]),
            }
            i += 2
        }
        let receipts = receipts.context("--receipts-dir is required")?;
        let queue = queue.context("--queue-dir is required")?;
        if !receipts.is_dir() || !queue.is_dir() {
            bail!("both input directories must already exist")
        }
        let report = audit(&receipts, &queue)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        Ok(!report["issues"].as_array().unwrap().is_empty())
    })();
    match result {
        Ok(true) => std::process::exit(2),
        Ok(false) => {}
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(1)
        }
    }
}
