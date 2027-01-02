use anyhow::Result;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::OnceLock,
};

/// Whether an intake failure is transient (retryable) or permanent (quarantine in dead-letter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureDisposition {
    /// Transient network, timeout, rate-limit, or 5xx error; safe to retry later.
    Transient,
    /// Permanently invalid, excluded, already solved/closed, or malformed problem;
    /// quarantine in dead-letter so future runs do not repeatedly refetch it.
    Permanent,
}

impl FailureDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Permanent => "permanent",
        }
    }

    pub fn from_str_code(s: &str) -> Option<Self> {
        match s {
            "transient" => Some(Self::Transient),
            "permanent" => Some(Self::Permanent),
            _ => None,
        }
    }
}

/// Structured intake failure reason used to separate retryable errors from dead-letter entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntakeFailure {
    /// Upstream HTTP status failure.
    HttpStatus { status: u16, detail: String },
    /// Network / timeout / transport I/O failure.
    Transport(String),
    /// Problem ID failed validation or matched the exclusion list.
    InvalidOrExcludedId(String),
    /// Problem is already solved, pending, or closed upstream.
    AlreadyClosed(String),
    /// Statement body failed structural validation (e.g. missing `theorem main`,
    /// forbidden `sorry`/`admit`/`axiom` before `theorem main`, or oversized).
    InvalidStatement(String),
    /// Upstream returned an unexpectedly malformed/truncated HTTP payload.
    UpstreamMalformed(String),
}

impl IntakeFailure {
    pub fn disposition(&self) -> FailureDisposition {
        classify_failure(self)
    }

    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::HttpStatus { .. } => "http_status",
            Self::Transport(_) => "transport",
            Self::InvalidOrExcludedId(_) => "invalid_or_excluded_id",
            Self::AlreadyClosed(_) => "already_closed",
            Self::InvalidStatement(_) => "invalid_statement",
            Self::UpstreamMalformed(_) => "upstream_malformed",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::HttpStatus { status, detail } => {
                if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {detail}")
                }
            }
            Self::Transport(msg)
            | Self::InvalidOrExcludedId(msg)
            | Self::AlreadyClosed(msg)
            | Self::InvalidStatement(msg)
            | Self::UpstreamMalformed(msg) => msg.clone(),
        }
    }
}

/// Classify an HTTP status code into transient vs permanent failure disposition.
///
/// Auth (`401`, `403`), rate limits (`429`), timeouts (`408`), and server errors (`5xx`)
/// are treated as transient so valid math problems are not permanently quarantined due to
/// temporary infrastructure or credential issues. `400`, `404`, `410`, `422`, and `451`
/// indicate permanently missing or invalid resources.
pub fn classify_http_status(status: u16, detail: &str) -> FailureDisposition {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("rate limit") || lower.contains("too many requests") {
        return FailureDisposition::Transient;
    }
    match status {
        408 | 425 | 429 | 500..=599 => FailureDisposition::Transient,
        401 | 403 => FailureDisposition::Transient,
        200..=299 | 400 | 404 | 410 | 422 | 451 => FailureDisposition::Permanent,
        _ => FailureDisposition::Transient,
    }
}

/// Classify an [`IntakeFailure`] into [`FailureDisposition::Transient`] or
/// [`FailureDisposition::Permanent`].
pub fn classify_failure(failure: &IntakeFailure) -> FailureDisposition {
    match failure {
        IntakeFailure::HttpStatus { status, detail } => classify_http_status(*status, detail),
        IntakeFailure::Transport(_) | IntakeFailure::UpstreamMalformed(_) => {
            FailureDisposition::Transient
        }
        IntakeFailure::InvalidOrExcludedId(_)
        | IntakeFailure::AlreadyClosed(_)
        | IntakeFailure::InvalidStatement(_) => FailureDisposition::Permanent,
    }
}

fn forbidden_preamble_regex() -> Result<&'static Regex> {
    static RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    match RE.get_or_init(|| Regex::new(r"\b(sorry|admit|axiom)\b").map_err(|e| e.to_string())) {
        Ok(re) => Ok(re),
        Err(e) => Err(anyhow::anyhow!("invalid preamble regex: {e}")),
    }
}

/// Inspect a problem ID and Lean statement text and return a permanent [`IntakeFailure`]
/// when the problem is structurally invalid or excluded.
pub fn classify_statement_failure(id: &str, statement: &str) -> Result<Option<IntakeFailure>> {
    if crate::excluded(id) {
        return Ok(Some(IntakeFailure::InvalidOrExcludedId(format!(
            "problem id `{id}` is invalid or excluded"
        ))));
    }
    if statement.trim().is_empty() {
        return Ok(Some(IntakeFailure::InvalidStatement(
            "statement file is empty".to_owned(),
        )));
    }
    if statement.chars().count() > 12_000 {
        return Ok(Some(IntakeFailure::InvalidStatement(
            "statement exceeds 12000 character cap".to_owned(),
        )));
    }
    let Some(idx) = statement.find("theorem main") else {
        return Ok(Some(IntakeFailure::InvalidStatement(
            "statement is missing `theorem main`".to_owned(),
        )));
    };
    if forbidden_preamble_regex()?.is_match(&statement[..idx]) {
        return Ok(Some(IntakeFailure::InvalidStatement(
            "forbidden sorry/admit/axiom appears before `theorem main`".to_owned(),
        )));
    }
    Ok(None)
}

/// A serialized dead-letter or transient-failure audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadLetterRecord {
    pub problem_id: String,
    pub disposition: FailureDisposition,
    pub reason_code: String,
    pub detail: String,
    pub recorded_at: String,
}

impl DeadLetterRecord {
    pub fn new(problem_id: impl Into<String>, failure: &IntakeFailure) -> Self {
        Self {
            problem_id: problem_id.into(),
            disposition: failure.disposition(),
            reason_code: failure.reason_code().to_owned(),
            detail: failure.detail(),
            recorded_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.problem_id,
            "disposition": self.disposition.as_str(),
            "reason": self.reason_code,
            "detail": self.detail,
            "recorded_at": self.recorded_at,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let problem_id = v.get("id")?.as_str()?.trim();
        if problem_id.is_empty() {
            return None;
        }
        let disposition = FailureDisposition::from_str_code(v.get("disposition")?.as_str()?)?;
        let reason_code = v
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let detail = v
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let recorded_at = v
            .get("recorded_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Some(Self {
            problem_id: problem_id.to_owned(),
            disposition,
            reason_code,
            detail,
            recorded_at,
        })
    }
}

/// Separates transient fetch failures (kept for retry) from permanently invalid/closed
/// problems (deduplicated and persisted to a dead-letter JSONL quarantine file).
#[derive(Debug, Default, Clone)]
pub struct QuarantineStore {
    permanent: BTreeMap<String, DeadLetterRecord>,
    transient: Vec<DeadLetterRecord>,
}

impl QuarantineStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load previously quarantined permanent dead-letter records from `path` if present.
    pub fn load_permanent(path: &Path) -> Result<Self> {
        let mut store = Self::new();
        if !path.exists() {
            return Ok(store);
        }
        for row in crate::read_jsonl(path) {
            if let Some(rec) = DeadLetterRecord::from_json(&row) {
                if rec.disposition == FailureDisposition::Permanent {
                    store.permanent.insert(rec.problem_id.clone(), rec);
                }
            }
        }
        Ok(store)
    }

    /// Classify and record a failure for `problem_id`.
    ///
    /// Permanent failures are deduplicated in the dead-letter map; transient failures
    /// are recorded separately for retry reporting and do not quarantine the problem ID.
    pub fn record(
        &mut self,
        problem_id: impl Into<String>,
        failure: &IntakeFailure,
    ) -> FailureDisposition {
        let rec = DeadLetterRecord::new(problem_id, failure);
        let disp = rec.disposition;
        match disp {
            FailureDisposition::Permanent => {
                self.permanent.insert(rec.problem_id.clone(), rec);
            }
            FailureDisposition::Transient => {
                self.transient.push(rec);
            }
        }
        disp
    }

    pub fn is_quarantined(&self, problem_id: &str) -> bool {
        self.permanent.contains_key(problem_id)
    }

    pub fn quarantined_ids(&self) -> HashSet<String> {
        self.permanent.keys().cloned().collect()
    }

    pub fn permanent_records(&self) -> Vec<&DeadLetterRecord> {
        self.permanent.values().collect()
    }

    pub fn transient_records(&self) -> &[DeadLetterRecord] {
        &self.transient
    }

    /// Persist all deduplicated permanent dead-letter records to `path` as JSONL.
    pub fn flush_permanent(&self, path: &Path) -> Result<usize> {
        let rows: Vec<Value> = self.permanent.values().map(DeadLetterRecord::to_json).collect();
        crate::write_jsonl(path, &rows)?;
        Ok(rows.len())
    }

    /// Persist transient retryable failures to `path` as JSONL.
    pub fn flush_transient(&self, path: &Path) -> Result<usize> {
        let rows: Vec<Value> = self.transient.iter().map(DeadLetterRecord::to_json).collect();
        crate::write_jsonl(path, &rows)?;
        Ok(rows.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_classification_separates_transient_and_permanent() {
        for status in [408, 425, 429, 500, 502, 503, 504, 522, 401, 403] {
            assert_eq!(
                classify_http_status(status, ""),
                FailureDisposition::Transient,
                "status {status} must be transient"
            );
        }
        assert_eq!(
            classify_http_status(403, "API rate limit exceeded"),
            FailureDisposition::Transient
        );
        for status in [200, 400, 404, 410, 422, 451] {
            assert_eq!(
                classify_http_status(status, "not found"),
                FailureDisposition::Permanent,
                "status {status} must be permanent"
            );
        }
    }

    #[test]
    fn failure_variants_classify_accurately() {
        assert_eq!(
            classify_failure(&IntakeFailure::Transport("connection reset".into())),
            FailureDisposition::Transient
        );
        assert_eq!(
            classify_failure(&IntakeFailure::UpstreamMalformed("truncated json".into())),
            FailureDisposition::Transient
        );
        assert_eq!(
            classify_failure(&IntakeFailure::HttpStatus {
                status: 503,
                detail: "service unavailable".into(),
            }),
            FailureDisposition::Transient
        );
        assert_eq!(
            classify_failure(&IntakeFailure::HttpStatus {
                status: 404,
                detail: "statement missing".into(),
            }),
            FailureDisposition::Permanent
        );
        assert_eq!(
            classify_failure(&IntakeFailure::InvalidOrExcludedId("Erdos128".into())),
            FailureDisposition::Permanent
        );
        assert_eq!(
            classify_failure(&IntakeFailure::AlreadyClosed("proof exists".into())),
            FailureDisposition::Permanent
        );
        assert_eq!(
            classify_failure(&IntakeFailure::InvalidStatement("missing theorem main".into())),
            FailureDisposition::Permanent
        );
    }

    #[test]
    fn classify_statement_failure_checks_id_structure_and_preamble() -> Result<()> {
        // Valid statement with `sorry` only inside theorem main body is OK.
        let valid_stmt = "import Mathlib\n\ndef helper (n : ℕ) := n + 1\n\ntheorem main : True := by\n  sorry\n";
        assert!(classify_statement_failure("mo-51001", valid_stmt)?.is_none());

        // Excluded ID
        assert!(matches!(
            classify_statement_failure("Erdos128", valid_stmt)?,
            Some(IntakeFailure::InvalidOrExcludedId(_))
        ));

        // Missing theorem main
        assert!(matches!(
            classify_statement_failure("mo-51002", "import Mathlib\ndef x := 1\n")?,
            Some(IntakeFailure::InvalidStatement(_))
        ));

        // Forbidden axiom/sorry before theorem main
        let bad_preamble = "axiom bogus : False\ntheorem main : True := by sorry\n";
        assert!(matches!(
            classify_statement_failure("mo-51003", bad_preamble)?,
            Some(IntakeFailure::InvalidStatement(_))
        ));

        // Oversized statement
        let huge = format!("-- {}\ntheorem main : True := by sorry\n", "a".repeat(12_050));
        assert!(matches!(
            classify_statement_failure("mo-51004", &huge)?,
            Some(IntakeFailure::InvalidStatement(_))
        ));

        // Empty statement
        assert!(matches!(
            classify_statement_failure("mo-51005", "   \n")?,
            Some(IntakeFailure::InvalidStatement(_))
        ));
        Ok(())
    }

    #[test]
    fn quarantine_store_separates_deduplicates_and_persists_permanent_failures() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dlq_path = tmp.path().join("queues/dead_letter.jsonl");
        let retry_path = tmp.path().join("queues/transient_retries.jsonl");

        let mut store = QuarantineStore::new();
        // Transient failures are NOT quarantined.
        assert_eq!(
            store.record("mo-50001", &IntakeFailure::Transport("timeout".into())),
            FailureDisposition::Transient
        );
        assert_eq!(
            store.record(
                "mo-50002",
                &IntakeFailure::HttpStatus {
                    status: 429,
                    detail: "too many requests".into(),
                }
            ),
            FailureDisposition::Transient
        );
        assert!(!store.is_quarantined("mo-50001"));
        assert!(!store.is_quarantined("mo-50002"));

        // Permanent failures ARE quarantined and deduplicated by problem_id.
        assert_eq!(
            store.record("mo-50003", &IntakeFailure::AlreadyClosed("proof exists".into())),
            FailureDisposition::Permanent
        );
        assert_eq!(
            store.record(
                "mo-50003",
                &IntakeFailure::HttpStatus {
                    status: 404,
                    detail: "gone".into(),
                }
            ),
            FailureDisposition::Permanent
        );
        assert_eq!(
            store.record("Erdos128", &IntakeFailure::InvalidOrExcludedId("excluded".into())),
            FailureDisposition::Permanent
        );

        assert!(store.is_quarantined("mo-50003"));
        assert!(store.is_quarantined("Erdos128"));
        assert_eq!(store.permanent_records().len(), 2);
        assert_eq!(store.transient_records().len(), 2);

        let written_perm = store.flush_permanent(&dlq_path)?;
        let written_trans = store.flush_transient(&retry_path)?;
        assert_eq!(written_perm, 2);
        assert_eq!(written_trans, 2);

        // Reloading from disk restores only permanent dead-letter IDs.
        let reloaded = QuarantineStore::load_permanent(&dlq_path)?;
        assert!(reloaded.is_quarantined("mo-50003"));
        assert!(reloaded.is_quarantined("Erdos128"));
        assert!(!reloaded.is_quarantined("mo-50001"));
        assert_eq!(reloaded.quarantined_ids().len(), 2);

        // Loading from transient file ignores transient records.
        let from_transient = QuarantineStore::load_permanent(&retry_path)?;
        assert!(from_transient.permanent_records().is_empty());
        Ok(())
    }
}
