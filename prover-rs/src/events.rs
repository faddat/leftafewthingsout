//! Structured crash-safe JSONL event logging for proof attempts.
//!
//! Each `ProverEvent` row is serialized as single-line JSON and durably appended
//! via `lafto_protocol::storage::append_jsonl_synced`.

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

static AXIOM_LIST_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"depends on axioms:\s*\[([^\]]*)\]").ok());
static FORBIDDEN_AXIOM_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"uses forbidden axioms:\s*([^\n\r"]+)"#).ok());

/// Structured telemetry record for a single prover attempt / outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct ProverEvent {
    pub timestamp: String,
    pub problem_id: String,
    pub model_slug: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: Option<f64>,
    pub lean_exit_code: Option<i32>,
    pub axioms: Vec<String>,
    pub latency_ms: u64,
}

impl ProverEvent {
    #[allow(clippy::too_many_arguments)]
    pub fn now(
        problem_id: impl Into<String>,
        model_slug: impl Into<String>,
        prompt_tokens: u64,
        completion_tokens: u64,
        cost_usd: Option<f64>,
        lean_exit_code: Option<i32>,
        axioms: Vec<String>,
        latency_ms: u64,
    ) -> Self {
        Self {
            timestamp: chrono::Utc::now().to_rfc3339(),
            problem_id: problem_id.into(),
            model_slug: model_slug.into(),
            prompt_tokens,
            completion_tokens,
            cost_usd,
            lean_exit_code,
            axioms,
            latency_ms,
        }
    }

    pub fn to_json_value(&self) -> Value {
        json!({
            "timestamp": self.timestamp,
            "problem_id": self.problem_id,
            "model_slug": self.model_slug,
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "cost_usd": self.cost_usd,
            "lean_exit_code": self.lean_exit_code,
            "axioms": self.axioms,
            "latency_ms": self.latency_ms,
        })
    }

    pub fn to_jsonl_line(&self) -> Result<String> {
        serde_json::to_string(&self.to_json_value()).context("serializing ProverEvent")
    }

    pub fn from_json_value(v: &Value) -> Result<Self> {
        let timestamp = v["timestamp"]
            .as_str()
            .context("ProverEvent missing string `timestamp`")?
            .to_owned();
        let problem_id = v["problem_id"]
            .as_str()
            .context("ProverEvent missing string `problem_id`")?
            .to_owned();
        let model_slug = v["model_slug"]
            .as_str()
            .context("ProverEvent missing string `model_slug`")?
            .to_owned();
        let prompt_tokens = v["prompt_tokens"]
            .as_u64()
            .context("ProverEvent missing u64 `prompt_tokens`")?;
        let completion_tokens = v["completion_tokens"]
            .as_u64()
            .context("ProverEvent missing u64 `completion_tokens`")?;
        let cost_usd = if v["cost_usd"].is_null() {
            None
        } else {
            Some(
                v["cost_usd"]
                    .as_f64()
                    .context("ProverEvent invalid `cost_usd`")?,
            )
        };
        let lean_exit_code = if v["lean_exit_code"].is_null() {
            None
        } else {
            let code = v["lean_exit_code"]
                .as_i64()
                .context("ProverEvent invalid `lean_exit_code`")?;
            Some(i32::try_from(code).context("ProverEvent `lean_exit_code` out of i32 range")?)
        };
        let axioms = v["axioms"]
            .as_array()
            .context("ProverEvent missing array `axioms`")?
            .iter()
            .map(|a| {
                a.as_str()
                    .context("ProverEvent axiom entry is not a string")
                    .map(str::to_owned)
            })
            .collect::<Result<Vec<_>>>()?;
        let latency_ms = v["latency_ms"]
            .as_u64()
            .context("ProverEvent missing u64 `latency_ms`")?;

        Ok(Self {
            timestamp,
            problem_id,
            model_slug,
            prompt_tokens,
            completion_tokens,
            cost_usd,
            lean_exit_code,
            axioms,
            latency_ms,
        })
    }

    /// Durably append this event as a single JSONL line synced to disk.
    pub fn append_to(&self, path: &Path) -> Result<()> {
        let line = self.to_jsonl_line()?;
        lafto_protocol::storage::append_jsonl_synced(path, &line)
            .with_context(|| format!("appending ProverEvent to {}", path.display()))
    }
}

/// Extract reported axiom names from a checker verdict JSON and/or Lean compiler output.
pub fn extract_axioms(verdict: &Value, output: &str) -> Vec<String> {
    let mut found = BTreeSet::new();

    if let Some(arr) = verdict["axioms"].as_array() {
        for item in arr {
            if let Some(ax) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                found.insert(ax.to_owned());
            }
        }
    }

    let reason = verdict["reason"].as_str().unwrap_or("");
    for text in [output, reason] {
        if let Some(re) = AXIOM_LIST_RE.as_ref() {
            for cap in re.captures_iter(text) {
                if let Some(list) = cap.get(1) {
                    for part in list.as_str().split(',') {
                        let ax = part.trim();
                        if !ax.is_empty() {
                            found.insert(ax.to_owned());
                        }
                    }
                }
            }
        }
        if let Some(re) = FORBIDDEN_AXIOM_RE.as_ref() {
            for cap in re.captures_iter(text) {
                if let Some(list) = cap.get(1) {
                    for part in list.as_str().split(',') {
                        let ax = part.trim();
                        if !ax.is_empty() {
                            found.insert(ax.to_owned());
                        }
                    }
                }
            }
        }
    }

    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn round_trips_prover_event_json_and_jsonl_persistence() {
        let ev1 = ProverEvent {
            timestamp: "2027-01-02T06:00:00Z".to_owned(),
            problem_id: "oeis-a000045".to_owned(),
            model_slug: "claude-sonnet-4-6".to_owned(),
            prompt_tokens: 1200,
            completion_tokens: 340,
            cost_usd: Some(0.0087),
            lean_exit_code: Some(0),
            axioms: vec!["Classical.choice".to_owned(), "propext".to_owned()],
            latency_ms: 4521,
        };
        let ev2 = ProverEvent {
            timestamp: "2027-01-02T06:01:00Z".to_owned(),
            problem_id: "mo-12345".to_owned(),
            model_slug: "gpt-5".to_owned(),
            prompt_tokens: 800,
            completion_tokens: 0,
            cost_usd: None,
            lean_exit_code: None,
            axioms: vec![],
            latency_ms: 150,
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("events.jsonl");
        ev1.append_to(&log_path).expect("append ev1");
        ev2.append_to(&log_path).expect("append ev2");

        let content = fs::read_to_string(&log_path).expect("read events.jsonl");
        let parsed: Vec<ProverEvent> = content
            .lines()
            .map(|line| {
                let val: Value = serde_json::from_str(line).expect("valid json line");
                ProverEvent::from_json_value(&val).expect("valid ProverEvent")
            })
            .collect();

        assert_eq!(parsed, vec![ev1, ev2]);
    }

    #[test]
    fn extracts_axioms_from_verdict_and_lean_output() {
        let verdict = json!({
            "verdict": "accepted",
            "axioms": ["Quot.sound"]
        });
        let output = "'OMA.solution' depends on axioms: [propext, Classical.choice, Quot.sound]\n";
        let axioms = extract_axioms(&verdict, output);
        assert_eq!(axioms, vec!["Classical.choice", "Quot.sound", "propext"]);

        let bad_verdict = json!({
            "verdict": "rejected",
            "reason": "uses forbidden axioms: Lean.ofReduceBool, sorryAx"
        });
        let bad_axioms = extract_axioms(&bad_verdict, "");
        assert_eq!(bad_axioms, vec!["Lean.ofReduceBool", "sorryAx"]);
    }
}
