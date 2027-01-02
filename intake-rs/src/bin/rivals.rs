#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{bail, Result};
use clap::Parser;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, SystemTime},
};
#[derive(Parser)]
struct Args {
    #[arg(required = true)]
    ids: Vec<String>,
    #[arg(long,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/../../watch"))]
    watch_dir: PathBuf,
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    #[arg(long, default_value = "https://lefttosolve.com")]
    site: String,
    #[arg(long, default_value = "faddat")]
    handle: String,
    #[arg(long)]
    dry: bool,
}
fn git(a: &Args, args: &[&str]) -> String {
    Command::new("git")
        .arg("-C")
        .arg(&a.repo)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}
fn exists(a: &Args, path: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(&a.repo)
        .args(["cat-file", "-e", &format!("upstream/main:{path}")])
        .output()
        .is_ok_and(|o| o.status.success())
}
fn times(a: &Args) -> Result<BTreeMap<String, String>> {
    let cf = a.watch_dir.join("merge_times.json");
    let mut d: Value = fs::read_to_string(&cf)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(json!({"head":"","t":{}}));
    let head = git(a, &["rev-parse", "upstream/main"]);
    if !head.is_empty() && head != lts_intake::s(&d, "head") {
        let old = lts_intake::s(&d, "head");
        let incremental = !old.is_empty()
            && Command::new("git")
                .arg("-C")
                .arg(&a.repo)
                .args(["merge-base", "--is-ancestor", old, &head])
                .output()
                .is_ok_and(|o| o.status.success());
        let range = if incremental {
            format!("{old}..{head}")
        } else {
            head.clone()
        };
        let text = git(
            a,
            &[
                "log",
                &range,
                "--first-parent",
                "-m",
                "--diff-filter=A",
                "--name-only",
                "--format=@%cI",
                "--",
                ":/statements",
                ":/reductions",
            ],
        );
        let mut stamp = String::new();
        let mut new = BTreeMap::new();
        for l in text.lines() {
            if let Some(t) = l.strip_prefix('@') {
                stamp = t.replace("+00:00", "Z")
            } else if l.ends_with(".lean") {
                new.insert(l.trim().to_owned(), stamp.clone());
            }
        }
        if !new.is_empty() {
            if incremental {
                for (k, v) in new {
                    if d["t"].get(&k).is_none() {
                        d["t"][k] = json!(v);
                    }
                }
            } else {
                d["t"] = json!(new);
            }
            d["head"] = json!(head);
            if !a.dry {
                let mut tmp = tempfile::NamedTempFile::new_in(&a.watch_dir)?;
                use std::io::Write;
                tmp.write_all(serde_json::to_string(&d)?.as_bytes())?;
                tmp.persist(cf)?;
            }
        }
    }
    Ok(serde_json::from_value(d["t"].clone()).unwrap_or_default())
}
fn title_has(title: &str, id: &str) -> bool {
    title.match_indices(id).any(|(i, _)| {
        let before = title[..i].chars().next_back();
        let tail = &title[i + id.len()..];
        let after = tail.chars().next();
        let boundary = before.is_none_or(|c| !c.is_alphanumeric() && !"_.-".contains(c))
            && after.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let reduction = [".R", ".H"].iter().any(|p| {
            tail.strip_prefix(p)
                .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        });
        boundary && !reduction
    })
}
fn gh(args: &[&str]) -> Option<String> {
    Command::new("gh")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}
fn run() -> Result<()> {
    let a = Args::parse();
    if a.ids.iter().any(|s| !lts_intake::valid(s)) {
        bail!("Invalid problem ID")
    }
    let idx = a.watch_dir.join("pr_index.tsv");
    if !idx.exists() {
        bail!("pr_index.tsv is missing: tell the coordinator")
    }
    let age = idx
        .metadata()?
        .modified()?
        .elapsed()
        .unwrap_or_default()
        .as_secs();
    if age > 120 {
        println!("WARNING: the PR index is {age} seconds old; treat CLEAR with caution")
    }
    let rows: Vec<Vec<String>> = fs::read_to_string(&idx)?
        .lines()
        .map(|l| l.split('\t').map(str::to_owned).collect())
        .collect();
    let stamp = a.watch_dir.join(".rivals_fetch_stamp");
    let fresh = stamp
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .is_some_and(|t| {
            SystemTime::now().duration_since(t).unwrap_or_default() < Duration::from_secs(45)
        });
    if !fresh && !a.dry {
        fs::write(&stamp, "")?;
        git(
            &a,
            &[
                "fetch",
                "-q",
                "--no-tags",
                "--negotiation-tip=upstream/main",
                "upstream",
                "main",
            ],
        );
    }
    let mtimes = times(&a)?;
    let mut early = HashMap::new();
    let mut unknown = HashMap::new();
    let paths = a
        .ids
        .iter()
        .take(60)
        .map(|i| format!("proofs/{i}.lean"))
        .collect::<Vec<_>>()
        .join(",");
    let c = lts_intake::client()?;
    let pending = c
        .get(format!("{}/api/pending", a.site.trim_end_matches('/')))
        .query(&[
            ("view", "earliest"),
            ("paths", paths.as_str()),
            ("by", a.handle.as_str()),
        ])
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>());
    match pending {
        Ok(v) => {
            for (path, v) in v["earliest"].as_object().into_iter().flatten() {
                if !v.is_object() || lts_intake::s(v, "by").eq_ignore_ascii_case(&a.handle) {
                    continue;
                }
                let Some(id) = path
                    .strip_prefix("proofs/")
                    .and_then(|s| s.strip_suffix(".lean"))
                else {
                    continue;
                };
                let n = v["pr"]
                    .as_u64()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| lts_intake::s(v, "pr").to_owned());
                let api = format!("repos/lefttosolve2/open-math-agents/pulls/{n}");
                match gh(&["api", &api, "--jq", ".state"]) {
                    Some(state) if state == "open" => {
                        match gh(&[
                            "api",
                            &format!("{api}/files?per_page=100"),
                            "--jq",
                            ".[].filename",
                        ]) {
                            Some(files) if files.lines().any(|f| f == path) => {
                                early.insert(id.to_owned(), v.clone());
                            }
                            None => {
                                unknown.insert(id.to_owned(), v.clone());
                            }
                            _ => {}
                        }
                    }
                    None => {
                        unknown.insert(id.to_owned(), v.clone());
                    }
                    _ => {}
                }
            }
        }
        Err(e) => println!(
            "WARNING: pending-site lookup failed; local verdicts are not fully confirmed: {e}"
        ),
    };
    let re = regex::Regex::new(r"^(.+\.R\d+)\.H\d+$")?;
    for pid in &a.ids {
        let pre = if let Some(m) = re.captures(pid) {
            format!("reductions/{}.lean", &m[1])
        } else {
            format!("statements/{pid}.lean")
        };
        let mut mt = mtimes.get(&pre).cloned().unwrap_or_else(|| {
            git(
                &a,
                &[
                    "log",
                    "upstream/main",
                    "--first-parent",
                    "-1",
                    "--format=%cI",
                    "--",
                    &format!(":/{pre}"),
                ],
            )
            .replace("+00:00", "Z")
        });
        if mt.is_empty() && exists(&a, &pre) {
            mt = git(
                &a,
                &["log", "upstream/main", "-1", "--format=%cI", "--", &pre],
            )
            .replace("+00:00", "Z");
            if mt.is_empty() {
                mt = "2026-11-30T10:55:00Z".into()
            }
        }
        let mut hits: Vec<_> = rows
            .iter()
            .filter(|r| r.len() >= 5 && title_has(&r[4], pid))
            .collect();
        hits.sort_by(|a, b| a[1].cmp(&b[1]));
        let after = hits.iter().any(|r| {
            r[2] != a.handle
                && !mt.is_empty()
                && r[1] >= mt
                && ["open", "merged"].contains(&r[3].as_str())
        });
        let mine = hits
            .iter()
            .find(|r| r[2] == a.handle && ["open", "merged"].contains(&r[3].as_str()));
        let verdict = if exists(&a, &format!("proofs/{pid}.lean")) {
            "PROVED"
        } else if mt.is_empty() {
            "NOT-MERGED"
        } else if a
            .watch_dir
            .join("prefiled")
            .join(format!("{pid}.lean"))
            .is_file()
        {
            "HELD"
        } else if after || early.contains_key(pid) {
            "RIVAL"
        } else {
            "CLEAR"
        };
        println!(
            "{pid}: {verdict}   merged {}{}",
            if mt.is_empty() { "-" } else { &mt },
            mine.map(|r| format!("   (we already have PR #{})", r[0]))
                .unwrap_or_default()
        );
        if let Some(v) = unknown.get(pid) {
            if verdict == "CLEAR" {
                println!("    UNVERIFIED: site lists PR #{} by {}; GitHub did not confirm it. Recheck before working this ID.",v["pr"],v["by"]);
            }
        }
        if let Some(v) = early.get(pid) {
            println!(
                "    EARLIER OPEN PR #{} by {} since {}",
                v["pr"], v["by"], v["since"]
            );
        }
        for r in hits {
            if r[2] == a.handle {
                continue;
            }
            let tag = if !mt.is_empty() && r[1] < mt {
                "void (before merge)"
            } else if ["open", "merged"].contains(&r[3].as_str()) {
                "LIVE"
            } else {
                "closed"
            };
            println!(
                "    #{} {} {} {} {tag}  {}",
                r[0],
                r[1],
                r[2],
                r[3],
                r[4].chars().take(60).collect::<String>()
            );
        }
    }
    Ok(())
}
fn main() {
    lts_intake::entry(run)
}
