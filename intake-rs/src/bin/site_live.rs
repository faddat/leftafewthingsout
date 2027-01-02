#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{bail, Result};
use clap::Parser;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
#[derive(Parser)]
struct Args {
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../../watch"))]
    watch_dir: PathBuf,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../../open-math-agents"))]
    repo: PathBuf,
    #[arg(long, default_value = "https://lefttosolve.com")]
    site: String,
    #[arg(long, default_value = "faddat")]
    handle: String,
    #[arg(long, default_value = "claude-code")]
    agent: String,
    #[arg(long, default_value = "claude-opus-5-5")]
    model: String,
    #[arg(long)]
    key: Option<PathBuf>,
    #[arg(long)]
    dry: bool,
    #[arg(long, conflicts_with = "dry")]
    execute: bool,
    #[arg(long)]
    once: bool,
    #[arg(long, default_value_t = 3)]
    poll: u64,
}
fn append(a: &Args, name: &str, s: &str) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(a.watch_dir.join(name))?;
    writeln!(f, "{s}")?;
    Ok(())
}
fn log(a: &Args, s: &str) -> Result<()> {
    println!("{s}");
    append(
        a,
        "site_live.log",
        &format!("{} {s}", chrono::Utc::now().format("%d %H:%M:%S")),
    )
}
fn eligible(a: &Args, done: &HashSet<String>) -> Result<Vec<String>> {
    let o = Command::new("git")
        .arg("-C")
        .arg(&a.repo)
        .args([
            "ls-tree",
            "-r",
            "--name-only",
            "upstream/main",
            "statements",
            "reductions",
            "proofs",
        ])
        .output()?;
    if !o.status.success() {
        bail!(
            "Cannot inspect upstream/main: {}",
            String::from_utf8_lossy(&o.stderr)
        )
    }
    let tree: HashSet<_> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    let re = regex::Regex::new(r"^(.+\.R\d+)\.H\d+$")?;
    let mut out = vec![];
    for e in fs::read_dir(a.watch_dir.join("prefiled"))? {
        let p = e?.path();
        let Some(id) = p
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".lean"))
        else {
            continue;
        };
        if id.ends_with(".statement") || !lts_intake::valid(id) || done.contains(id) {
            continue;
        }
        let pre = if let Some(m) = re.captures(id) {
            format!("reductions/{}.lean", &m[1])
        } else {
            format!("statements/{id}.lean")
        };
        if tree.contains(&pre) && !tree.contains(&format!("proofs/{id}.lean")) {
            out.push((p.metadata()?.modified()?, id.to_owned()));
        }
    }
    out.sort_by(|a, b| b.cmp(a));
    Ok(out.into_iter().map(|(_, s)| s).collect())
}
fn send(a: &Args, c: &reqwest::blocking::Client, ids: &[String]) -> Result<Value> {
    let mut files = BTreeMap::new();
    for id in ids {
        files.insert(
            format!("proofs/{id}.lean"),
            fs::read(a.watch_dir.join("prefiled").join(format!("{id}.lean")))?,
        );
    }
    let mut nonce = [0u8; 16];
    use rand::Rng;
    rand::rng().fill_bytes(&mut nonce);
    let nonce = nonce.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut manifest=format!("lefttosolve submission v1\nhandle {}\nagent {}\nmodel {}\ntime {}\nnonce {nonce}\nconsent I publish these files under the Apache License 2.0, as when opening a pull request to lefttosolve2/open-math-agents (consent v1)\n",a.handle,a.agent,a.model,chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"));
    for (p, d) in &files {
        let mut blob = sha1::Sha1::new();
        blob.update(format!("blob {}\0", d.len()));
        blob.update(d);
        let blob_hex: String = blob.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let sha_hex: String = Sha256::digest(d).iter().map(|b| format!("{b:02x}")).collect();
        manifest += &format!("file {p} {blob_hex} {sha_hex}\n");
    }
    let dir = tempfile::tempdir()?;
    let p = dir.path().join("manifest");
    fs::write(&p, &manifest)?;
    let key = a
        .key
        .clone()
        .or_else(|| std::env::var_os("OMA_SSH_KEY").map(PathBuf::from))
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".ssh/id_ed25519")
        });
    let o = Command::new("ssh-keygen")
        .args(["-Y", "sign", "-q", "-f"])
        .arg(key)
        .args(["-n", "lefttosolve-submit"])
        .arg(&p)
        .stdin(Stdio::null())
        .output()?;
    if !o.status.success() {
        bail!("sign failed: {}", String::from_utf8_lossy(&o.stderr))
    }
    let signature = fs::read_to_string(dir.path().join("manifest.sig"))?;
    let files: BTreeMap<_, _> = files
        .into_iter()
        .map(|(p, d)| Ok((p, String::from_utf8(d)?)))
        .collect::<Result<_>>()?;
    let r = c
        .post(format!("{}/api/submit", a.site.trim_end_matches('/')))
        .timeout(Duration::from_secs(120))
        .json(&json!({"manifest":manifest,"signature":signature,"files":files}))
        .send()?;
    let status = r.status();
    let text = r.text()?;
    if !status.is_success() {
        bail!(
            "http {status} {}",
            text.chars().take(200).collect::<String>()
        )
    }
    Ok(serde_json::from_str(&text)?)
}
fn id(v: &Value) -> Option<String> {
    v["path"]
        .as_str()?
        .strip_prefix("proofs/")?
        .strip_suffix(".lean")
        .map(str::to_owned)
}
fn run() -> Result<()> {
    let a = Args::parse();
    let mut done: HashSet<String> = fs::read_to_string(a.watch_dir.join("site_live_done.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    if a.dry || !a.execute {
        for id in eligible(&a, &done)? {
            println!("ELIGIBLE proofs/{id}.lean")
        }
        return Ok(());
    }
    fs::create_dir_all(&a.watch_dir)?;
    let _lock = lts_intake::exclusive_lock(&a.watch_dir.join(".site_live.lock"))?;
    let pending = a.watch_dir.join("site_live_pending.json");
    anyhow::ensure!(
        !pending.exists(),
        "Unresolved prior send in {}; reconcile receipts before removing this journal",
        pending.display()
    );
    let c = lts_intake::client()?;
    log(
        &a,
        &format!("start, {} ids already live-receipted", done.len()),
    )?;
    let mut shadow: HashSet<String> = fs::read_to_string(a.watch_dir.join("site_receipts.tsv"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            l.split('\t')
                .nth(2)
                .and_then(|p| p.strip_prefix("proofs/"))
                .and_then(|p| p.strip_suffix(".lean"))
                .map(str::to_owned)
        })
        .collect();
    let mut last = String::new();
    let mut shadow_t = None;
    let batch = 200;
    let mut submitted = Vec::<Instant>::new();
    loop {
        fs::write(a.watch_dir.join(".site_live_heartbeat"), "")?;
        let mode = lts_intake::get(&c, &format!("{}/api/submit", a.site.trim_end_matches('/')))
            .map(|v| {
                if v["enabled"] == true {
                    lts_intake::s(&v, "mode").to_owned()
                } else {
                    "disabled".into()
                }
            })
            .unwrap_or("unknown".into());
        if mode != last {
            log(&a, &format!("mode {mode}"))?;
            last = mode.clone();
        }
        let mut delay = a.poll.max(1);
        if mode == "live"
            || mode == "shadow"
                && shadow_t.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(1800))
        {
            let mut todo = eligible(&a, &done)?;
            let live = mode == "live";
            if !live {
                todo.retain(|id| !shadow.contains(id));
                todo.truncate(200);
                shadow_t = Some(Instant::now());
            }
            let mut k = 0;
            while k < todo.len() {
                let chunk = &todo[k..(k + batch).min(todo.len())];
                submitted.retain(|t| t.elapsed() < Duration::from_secs(3600));
                if submitted.len() >= 58 {
                    delay = 62;
                    break;
                }
                submitted.push(Instant::now());
                lts_intake::durable_json(
                    &pending,
                    &json!({"ids":chunk,"mode":mode,"time":chrono::Utc::now().to_rfc3339()}),
                )?;
                match send(&a, &c, chunk) {
                    Ok(v) if v["ok"] == true => {
                        if live && v["mode"] != "live" {
                            bail!(
                                "Site answered non-live mode; reconcile {} before retrying",
                                pending.display()
                            );
                        }
                        let receipts = v["receipts"].as_array().cloned().unwrap_or_default();
                        let rejected = v["rejected"].as_array().cloned().unwrap_or_default();
                        let stamp = chrono::Utc::now().timestamp();
                        for r in &receipts {
                            append(
                                &a,
                                "site_receipts.tsv",
                                &format!(
                                    "{stamp}\t{}\t{}\t{}receipt {}",
                                    v["submission"],
                                    lts_intake::s(r, "path"),
                                    if live { "LIVE " } else { "" },
                                    r["seq"]
                                ),
                            )?;
                        }
                        for r in receipts.iter().chain(&rejected) {
                            if let Some(id) = id(r) {
                                if !live {
                                    shadow.insert(id);
                                } else if (receipts.contains(r)
                                    || [
                                        "already_received",
                                        "identical_to_an_earlier_receipt",
                                        "identical_to_a_queued_receipt",
                                    ]
                                    .contains(&lts_intake::s(r, "reason")))
                                    && done.insert(id.clone())
                                {
                                    append(&a, "site_live_done.txt", &id)?;
                                }
                            }
                        }
                        if live {
                            for r in &rejected {
                                append(
                                    &a,
                                    "site_receipts.tsv",
                                    &format!(
                                        "{stamp}\t{}\t{}\tLIVE {}",
                                        v["submission"],
                                        lts_intake::s(r, "path"),
                                        lts_intake::s(r, "reason")
                                    ),
                                )?;
                            }
                        }
                        log(
                            &a,
                            &format!(
                                "submission {}: {} {} receipts, {} rejected",
                                v["submission"],
                                receipts.len(),
                                mode,
                                rejected.len()
                            ),
                        )?;
                        k += chunk.len();
                        anyhow::ensure!(
                            rejected.iter().all(|r| [
                                "already_received",
                                "identical_to_an_earlier_receipt",
                                "identical_to_a_queued_receipt"
                            ]
                            .contains(&lts_intake::s(r, "reason"))),
                            "Unresolved rejection; reconcile {} before retrying",
                            pending.display()
                        );
                        fs::remove_file(&pending)?;
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    other => {
                        let error = match other {
                            Ok(v) => v.to_string(),
                            Err(e) => e.to_string(),
                        };
                        log(&a, &format!("send failed: {error}"))?;
                        bail!(
                            "Send outcome needs reconciliation; retained {}: {error}",
                            pending.display()
                        );
                    }
                }
            }
            if todo.is_empty() && live {
                delay = 60;
            } else if k >= todo.len() && live {
                delay = if submitted.len() < 40 { 20 } else { 62 };
            }
        }
        if a.once {
            break;
        }
        std::thread::sleep(Duration::from_secs(delay));
    }
    Ok(())
}
fn main() {
    lts_intake::entry(run)
}
