#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::Result;
use clap::Parser;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    process::Command,
    time::Duration,
};
#[derive(Parser)]
struct Args {
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../../watch"))]
    watch_dir: PathBuf,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../../open-math-agents"))]
    repo: PathBuf,
    #[arg(long, default_value = "https://lefttosolve.com")]
    site: String,
    #[arg(long)]
    dry: bool,
}
fn run() -> Result<()> {
    let a = Args::parse();
    let c = lts_intake::client()?;
    let filed: HashSet<String> = fs::read_to_string(a.watch_dir.join("pr_backlog.log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(" FILED https"))
        .filter_map(|l| {
            l.split_once(" FILED https")
                .and_then(|(prefix, _)| prefix.split_whitespace().last())
                .map(str::to_owned)
        })
        .collect();
    let mut paths = fs::read_dir(a.watch_dir.join("prefiled"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "lean"))
        .collect::<Vec<_>>();
    paths.sort();
    let adapted = Regex::new(r"(?m)^-- adapted from proofs/(\S+)\.lean\b.*$")?;
    let tags = Regex::new(r"<[^>]+>")?;
    let cite = Regex::new(r"Cite this result:\s*@([A-Za-z0-9-]+)")?;
    let author = Regex::new(r"^(?:\d+\+)?([A-Za-z0-9-]+)@users\.noreply\.github\.com$")?;
    let mut cache = HashMap::<String, Option<String>>::new();
    let (mut n, mut changed, mut unknown) = (0, 0, 0);
    let mut ok = vec![];
    for p in paths {
        let text = fs::read_to_string(&p)?;
        let Some(cap) = adapted.captures(&text) else {
            continue;
        };
        n += 1;
        let sid = &cap[1];
        let id = p
            .file_stem()
            .ok_or_else(|| anyhow::anyhow!("missing file stem for {}", p.display()))?
            .to_string_lossy();
        if !cache.contains_key(sid) {
            let mut h = None;
            for _ in 0..3 {
                if let Ok(r) = c
                    .get(format!("{}/p/{sid}", a.site.trim_end_matches('/')))
                    .timeout(Duration::from_secs(25))
                    .send()
                {
                    if let Ok(html) = r.text() {
                        let clean = tags.replace_all(&html, " ");
                        if let Some(m) = cite.captures(&clean) {
                            h = Some(m[1].to_owned());
                            break;
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(3));
            }
            if h.is_none() {
                let o = Command::new("git")
                    .arg("-C")
                    .arg(&a.repo)
                    .args([
                        "log",
                        "--diff-filter=A",
                        "--format=%s|%ae",
                        "upstream/main",
                        "--",
                        &format!("proofs/{sid}.lean"),
                    ])
                    .output()?;
                if o.status.success() {
                    if let Some(line) = String::from_utf8_lossy(&o.stdout).lines().last() {
                        if let Some((sub, email)) = line.rsplit_once('|') {
                            if sub.trim() == format!("proof: {sid}") {
                                if let Some(m) = author.captures(email) {
                                    if !m[1].contains("bot") {
                                        h = Some(m[1].to_owned())
                                    }
                                }
                            }
                        }
                    }
                }
            }
            cache.insert(sid.into(), h);
            std::thread::sleep(Duration::from_millis(700));
        }
        let Some(h) = cache.get(sid).and_then(|v| v.as_ref()) else {
            unknown += 1;
            println!("UNKNOWN {id} <- {sid}");
            continue;
        };
        ok.push(id.to_string());
        let new = format!("-- adapted from proofs/{sid}.lean by @{h}");
        let old = cap
            .get(0)
            .ok_or_else(|| anyhow::anyhow!("regex capture group 0 missing for {id}"))?;
        if new != old.as_str() {
            changed += 1;
            println!(
                "{}fix {id} -> @{h}",
                if filed.contains(id.as_ref()) {
                    "FILED-ALREADY "
                } else {
                    ""
                }
            );
            if !a.dry && !filed.contains(id.as_ref()) {
                let mut updated = text.clone();
                updated.replace_range(old.range(), &new);
                fs::write(&p, updated)?;
            }
        }
    }
    if !a.dry {
        fs::write(a.watch_dir.join("credit_ok.txt"), ok.join("\n") + "\n")?;
    }
    println!("{n} adapted proofs, {changed} changed, {unknown} unknown");
    Ok(())
}
fn main() {
    lts_intake::entry(run)
}
