//! Validator for `configs/lean-toolchain.pins` against a target Lean 4 / Mathlib checkout.
//!
//! Ensures the Lean toolchain version, pinned Mathlib revision (from `lake-manifest.json`),
//! and optional `formal-conjectures` git revision match before launching expensive proof runs.

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainPins {
    pub lean_toolchain: String,
    pub mathlib_rev: String,
    pub formal_conjectures_rev: Option<String>,
    pub max_submit_batch: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainCheckReport {
    pub checkout_dir: PathBuf,
    pub observed_lean_toolchain: String,
    pub observed_mathlib_rev: String,
    pub observed_formal_conjectures_rev: Option<String>,
}

impl ToolchainPins {
    /// Parse `KEY=VALUE` pin assignments, ignoring comments (`#`) and blank lines.
    pub fn parse(content: &str) -> Result<Self> {
        let mut map = BTreeMap::new();
        for (idx, raw_line) in content.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                bail!(
                    "invalid pin syntax on line {}: expected KEY=VALUE",
                    idx + 1
                );
            };
            let key = key.trim();
            let value = value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_owned();
            if !key.is_empty() {
                map.insert(key.to_owned(), value);
            }
        }

        let lean_toolchain = map
            .remove("LEAN_TOOLCHAIN")
            .filter(|v| !v.is_empty())
            .context("lean-toolchain.pins missing required key LEAN_TOOLCHAIN")?;
        let mathlib_rev = map
            .remove("MATHLIB_REV")
            .filter(|v| !v.is_empty())
            .context("lean-toolchain.pins missing required key MATHLIB_REV")?;
        let formal_conjectures_rev = map
            .remove("FORMAL_CONJECTURES_REV")
            .filter(|v| !v.is_empty());
        let max_submit_batch = match map.remove("MAX_SUBMIT_BATCH").filter(|v| !v.is_empty()) {
            Some(raw) => Some(
                raw.parse::<usize>()
                    .with_context(|| format!("invalid MAX_SUBMIT_BATCH value `{raw}`"))?,
            ),
            None => None,
        };

        Ok(Self {
            lean_toolchain,
            mathlib_rev,
            formal_conjectures_rev,
            max_submit_batch,
        })
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading toolchain pins {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

/// Locate the default `configs/lean-toolchain.pins` path (honoring `LTS_TOOLCHAIN_PINS`).
pub fn default_pins_path() -> PathBuf {
    if let Some(env_path) = std::env::var_os("LTS_TOOLCHAIN_PINS") {
        return PathBuf::from(env_path);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("configs/lean-toolchain.pins"))
        .unwrap_or_else(|| PathBuf::from("configs/lean-toolchain.pins"))
}

/// Resolve the active Lean/Mathlib checkout directory from an OMA repo or direct checkout path.
pub fn resolve_checkout_dir(target: &Path) -> Result<PathBuf> {
    if let Some(env_fc) = std::env::var_os("OMA_FC") {
        let p = PathBuf::from(env_fc);
        if p.is_dir() {
            return Ok(p);
        }
    }
    if target.join("lean-toolchain").is_file() || target.join("lake-manifest.json").is_file() {
        return Ok(target.to_path_buf());
    }
    for rel in [".oma/slots/fc_0", ".oma/formal-conjectures"] {
        let candidate = target.join(rel);
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    bail!(
        "could not locate Lean/Mathlib checkout under {} (expected lean-toolchain, .oma/slots/fc_0, or .oma/formal-conjectures)",
        target.display()
    )
}

fn extract_mathlib_rev(manifest: &Value) -> Result<String> {
    let packages = manifest["packages"]
        .as_array()
        .context("lake-manifest.json missing `packages` array")?;
    for pkg in packages {
        if pkg["name"].as_str() == Some("mathlib") {
            let rev = pkg["rev"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("mathlib entry in lake-manifest.json missing `rev`")?;
            return Ok(rev.to_owned());
        }
    }
    bail!("lake-manifest.json does not contain a `mathlib` package entry")
}

fn git_head_rev(dir: &Path) -> Result<Option<String>> {
    if !dir.join(".git").exists() {
        return Ok(None);
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .with_context(|| format!("running git rev-parse HEAD in {}", dir.display()))?;
    ensure!(
        out.status.success(),
        "git rev-parse HEAD failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let rev = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((!rev.is_empty()).then_some(rev))
}

/// Validate a target Lean/Mathlib checkout (or OMA repo) against `pins`.
pub fn validate_checkout(target: &Path, pins: &ToolchainPins) -> Result<ToolchainCheckReport> {
    let checkout_dir = resolve_checkout_dir(target)?;

    let toolchain_path = checkout_dir.join("lean-toolchain");
    let observed_lean_toolchain = fs::read_to_string(&toolchain_path)
        .with_context(|| format!("reading {}", toolchain_path.display()))?
        .trim()
        .to_owned();
    ensure!(
        observed_lean_toolchain == pins.lean_toolchain,
        "lean-toolchain mismatch in {}: found `{}`, expected pinned `{}`",
        checkout_dir.display(),
        observed_lean_toolchain,
        pins.lean_toolchain
    );

    let manifest_path = checkout_dir.join("lake-manifest.json");
    let manifest_text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest: Value = serde_json::from_str(&manifest_text)
        .with_context(|| format!("parsing {}", manifest_path.display()))?;
    let observed_mathlib_rev = extract_mathlib_rev(&manifest)
        .with_context(|| format!("inspecting {}", manifest_path.display()))?;
    ensure!(
        observed_mathlib_rev == pins.mathlib_rev,
        "Mathlib revision mismatch in {}: found `{}`, expected pinned `{}`",
        checkout_dir.display(),
        observed_mathlib_rev,
        pins.mathlib_rev
    );

    let observed_formal_conjectures_rev = git_head_rev(&checkout_dir)?;
    if let (Some(expected_fc), Some(observed_fc)) = (
        pins.formal_conjectures_rev.as_deref(),
        observed_formal_conjectures_rev.as_deref(),
    ) {
        ensure!(
            observed_fc == expected_fc,
            "formal-conjectures HEAD mismatch in {}: found `{}`, expected pinned `{}`",
            checkout_dir.display(),
            observed_fc,
            expected_fc
        );
    }

    Ok(ToolchainCheckReport {
        checkout_dir,
        observed_lean_toolchain,
        observed_mathlib_rev,
        observed_formal_conjectures_rev,
    })
}

/// Validate `target` against `configs/lean-toolchain.pins` (or `LTS_TOOLCHAIN_PINS`).
pub fn validate_against_default_pins(target: &Path) -> Result<ToolchainCheckReport> {
    let pins_path = default_pins_path();
    let pins = ToolchainPins::from_file(&pins_path)?;
    validate_checkout(target, &pins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_valid_pins_and_repo_config() {
        let sample = r#"
# comment
LEAN_TOOLCHAIN=leanprover/lean4:v4.33.1
MATHLIB_REV="0df444a360eaa60ab8c11dca51a86af692955474"
FORMAL_CONJECTURES_REV=9097e2f90e66d2f6244209cb1c07f7120d17ec53
MAX_SUBMIT_BATCH=200
"#;
        let pins = ToolchainPins::parse(sample).expect("parse sample pins");
        assert_eq!(pins.lean_toolchain, "leanprover/lean4:v4.33.1");
        assert_eq!(pins.mathlib_rev, "0df444a360eaa60ab8c11dca51a86af692955474");
        assert_eq!(
            pins.formal_conjectures_rev.as_deref(),
            Some("9097e2f90e66d2f6244209cb1c07f7120d17ec53")
        );
        assert_eq!(pins.max_submit_batch, Some(200));

        // Verify the checked-in configs/lean-toolchain.pins file parses cleanly.
        let repo_pins = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("prover-rs has parent dir")
            .join("configs/lean-toolchain.pins");
        let parsed = ToolchainPins::from_file(&repo_pins).expect("parse repo lean-toolchain.pins");
        assert!(!parsed.lean_toolchain.is_empty());
        assert!(!parsed.mathlib_rev.is_empty());
    }

    #[test]
    fn rejects_malformed_or_incomplete_pins() {
        assert!(ToolchainPins::parse("LEAN_TOOLCHAIN=v4.33.1\n").is_err());
        assert!(ToolchainPins::parse("MATHLIB_REV=abc123\n").is_err());
        assert!(ToolchainPins::parse("NOT_A_KEY_VALUE_LINE\n").is_err());
    }

    #[test]
    fn validates_matching_and_mismatched_checkouts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let slot = dir.path().join(".oma/slots/fc_0");
        fs::create_dir_all(&slot).expect("create slot dir");
        fs::write(slot.join("lean-toolchain"), "leanprover/lean4:v4.33.1\n")
            .expect("write lean-toolchain");
        let manifest = json!({
            "version": "1.2.0",
            "packages": [
                {"name": "mathlib", "rev": "0df444a360eaa60ab8c11dca51a86af692955474"}
            ]
        });
        fs::write(slot.join("lake-manifest.json"), manifest.to_string())
            .expect("write lake-manifest");

        let pins = ToolchainPins {
            lean_toolchain: "leanprover/lean4:v4.33.1".to_owned(),
            mathlib_rev: "0df444a360eaa60ab8c11dca51a86af692955474".to_owned(),
            formal_conjectures_rev: None,
            max_submit_batch: Some(200),
        };

        let report = validate_checkout(dir.path(), &pins).expect("matching checkout succeeds");
        assert_eq!(report.observed_lean_toolchain, "leanprover/lean4:v4.33.1");
        assert_eq!(
            report.observed_mathlib_rev,
            "0df444a360eaa60ab8c11dca51a86af692955474"
        );

        let wrong_toolchain = ToolchainPins {
            lean_toolchain: "leanprover/lean4:v4.20.0".to_owned(),
            ..pins.clone()
        };
        let err = validate_checkout(&slot, &wrong_toolchain).expect_err("toolchain mismatch");
        assert!(err.to_string().contains("lean-toolchain mismatch"));

        let wrong_mathlib = ToolchainPins {
            mathlib_rev: "deadbeef".to_owned(),
            ..pins
        };
        let err = validate_checkout(&slot, &wrong_mathlib).expect_err("mathlib mismatch");
        assert!(err.to_string().contains("Mathlib revision mismatch"));
    }
}
