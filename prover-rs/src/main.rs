#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Value as V};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};
mod report;
mod runner;
mod scorer;
const OMA: &str = "/Users/faddat/last-math/oma_live";
const ROOT: &str = "/Users/faddat/last-math/lts_harness";
const RECEIPTS: &str = "/Users/faddat/last-math/lts_receipts/receipts.tsv";
#[derive(Parser)]
#[command(about = "Left to Solve proof harness, scoring and telemetry")]
struct Cli {
    #[command(subcommand)]
    command: Mode,
}
#[derive(Subcommand)]
enum Mode {
    /// Inspect effective token prices without contacting any provider.
    Pricing {
        /// JSON configuration or directory of JSON configurations.
        path: PathBuf,
    },
    Catalog {
        #[arg(long,default_value=OMA)]
        oma_dir: PathBuf,
    },
    #[command(alias = "run-harness")]
    Run {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        benchmark: PathBuf,
        #[arg(long,default_value=OMA)]
        oma_dir: PathBuf,
        #[arg(long, default_value = "/Users/faddat/last-math/lts_harness/runs")]
        runs_dir: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        live_submit: bool,
        #[arg(long)]
        run_id: Option<String>,
    },
    #[command(alias = "score")]
    Scorer {
        #[arg(long,default_value=OMA)]
        oma_dir: PathBuf,
        #[arg(long,default_value=RECEIPTS)]
        receipts: PathBuf,
        #[arg(long,default_value=ROOT)]
        out_dir: PathBuf,
    },
    Report {
        #[arg(long, default_value = "/Users/faddat/last-math/lts_harness/runs")]
        runs_dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Statically lint a Lean 4 proof file in pure Rust (zero Python/bash).
    Lint {
        /// Path to the Lean 4 proof file.
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Validate the target Lean/Mathlib checkout against `configs/lean-toolchain.pins`.
    CheckToolchain {
        #[arg(long,default_value=OMA)]
        oma_dir: PathBuf,
        #[arg(long)]
        pins: Option<PathBuf>,
    },
    #[command(alias = "audit-agy-arms")]
    Audit {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long,default_value=OMA)]
        oma_dir: PathBuf,
        #[arg(long,default_value=RECEIPTS)]
        receipts: PathBuf,
        #[arg(long, default_value = "/Users/faddat/.gemini/antigravity-cli/brain")]
        brain_dir: PathBuf,
    },
}
fn main() -> Result<()> {
    match Cli::parse().command {
        Mode::Catalog { oma_dir } => {
            println!("{}", serde_json::to_string(&scorer::catalog(&oma_dir)?.0)?)
        }
        Mode::Scorer {
            oma_dir,
            receipts,
            out_dir,
        } => println!(
            "{}",
            serde_json::to_string_pretty(&scorer::build(&oma_dir, &receipts, &out_dir)?)?
        ),
        Mode::Pricing { path } => runner::pricing(&path)?,
        Mode::Report { runs_dir, json } => report::report(&runs_dir, json)?,
        Mode::Lint { file, json } => {
            let report = lts_prover::lint::lint_file(&file)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report.to_json())?);
            } else {
                println!("{}: {}", file.display(), report.summary());
            }
            anyhow::ensure!(report.ok, "Lean static lint failed: {}", report.summary());
        }
        Mode::CheckToolchain { oma_dir, pins } => {
            let pins_path = pins.unwrap_or_else(lts_prover::toolchain::default_pins_path);
            let loaded = lts_prover::toolchain::ToolchainPins::from_file(&pins_path)?;
            let report = lts_prover::toolchain::validate_checkout(&oma_dir, &loaded)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "checkout_dir": report.checkout_dir,
                    "lean_toolchain": report.observed_lean_toolchain,
                    "mathlib_rev": report.observed_mathlib_rev,
                    "formal_conjectures_rev": report.observed_formal_conjectures_rev,
                }))?
            );
        }
        Mode::Audit {
            manifest,
            oma_dir,
            receipts,
            brain_dir,
        } => report::audit(&manifest, &oma_dir, &receipts, &brain_dir)?,
        Mode::Run {
            config,
            benchmark,
            oma_dir,
            runs_dir,
            offset,
            limit,
            live_submit,
            run_id,
        } => runner::run(
            &config,
            &benchmark,
            &oma_dir,
            &runs_dir,
            offset,
            limit,
            live_submit,
            run_id,
        )?,
    }
    Ok(())
}
fn read(p: &Path) -> Result<V> {
    let mut s = String::new();
    if p.extension().is_some_and(|x| x == "gz") {
        flate2::read::GzDecoder::new(fs::File::open(p)?).read_to_string(&mut s)?;
    } else {
        s = fs::read_to_string(p)?;
    }
    serde_json::from_str(&s).with_context(|| format!("reading {}", p.display()))
}
fn lines(p: &Path) -> Result<Vec<V>> {
    fs::read_to_string(p)?
        .lines()
        .filter(|x| !x.trim().is_empty())
        .map(|x| Ok(serde_json::from_str(x)?))
        .collect()
}
fn s<'a>(v: &'a V, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn n(v: &V, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.)
}
fn num(v: &V, k: &str, d: f64) -> f64 {
    v[k].as_f64().unwrap_or(d)
}
fn round(x: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (x * m).round_ties_even() / m
}
fn hash(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn entries(p: &Path) -> Result<Vec<PathBuf>> {
    if !p.exists() {
        return Ok(vec![]);
    }
    let mut a = fs::read_dir(p)?
        .map(|x| x.map(|x| x.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    a.sort();
    Ok(a)
}
fn write_lines(p: &Path, rows: &[V]) -> Result<()> {
    let mut f = fs::File::create(p)?;
    for v in rows {
        writeln!(f, "{}", v)?;
    }
    Ok(())
}
fn ratio(a: f64, b: f64, m: f64) -> f64 {
    if b > 0. {
        a / b * m
    } else {
        0.
    }
}
