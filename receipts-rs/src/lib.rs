#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use rand::Rng;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAX_SUBMIT_BATCH: usize = 200;
pub const RECEIPTS_HEADER: &str =
    "timestamp\tsubmission_id\tmode\tpr_number\tpath\tsha256\tstatus\treceipt_seq";
pub const LEDGER_LOCK_FILE: &str = ".archive.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainPins {
    pub lean_toolchain: String,
    pub mathlib_rev: String,
    pub formal_conjectures_rev: String,
    pub max_submit_batch: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryDisposition {
    Retryable,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: usize,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_delay: Duration::from_secs(2),
            max_delay: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome<T, E> {
    Done(T),
    Retry(E),
    Fatal(E),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    TransientInfra,
    MathematicalRejection,
    TerminalOther,
}

impl FailureKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TransientInfra => "transient_infra",
            Self::MathematicalRejection => "math_rejected",
            Self::TerminalOther => "terminal_other",
        }
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::TransientInfra)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineRecord {
    pub repo_path: String,
    pub sha256: String,
    pub kind: FailureKind,
    pub reason: String,
    pub http_status: Option<u16>,
    pub entry_path: PathBuf,
}

pub fn root() -> PathBuf {
    env::var_os("LTS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            manifest_dir
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or(manifest_dir)
        })
}
fn repo() -> PathBuf {
    env::var_os("OMA_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("oma_live"))
}
fn receipts() -> PathBuf {
    env::var_os("LTS_RECEIPTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("lts_receipts"))
}
fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn sha(data: &[u8]) -> String {
    sha256_hex(data)
}
pub fn valid_repo_path(path: &str) -> bool {
    let Some((prefix, file)) = path.split_once('/') else {
        return false;
    };
    if !matches!(prefix, "proofs" | "reductions" | "statements") {
        return false;
    }
    let Some(stem) = file.strip_suffix(".lean") else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'\'' | b'-'))
}
fn valid(path: &str) -> bool {
    valid_repo_path(path)
}
fn validate(path: &str) -> Result<()> {
    if !valid(path) {
        bail!("invalid repository path: {path}")
    }
    Ok(())
}
pub fn validate_batch_size(count: usize) -> Result<()> {
    if count == 0 {
        bail!("no files supplied");
    }
    if count > MAX_SUBMIT_BATCH {
        bail!("batch size {count} exceeds MAX_SUBMIT_BATCH ({MAX_SUBMIT_BATCH})");
    }
    Ok(())
}
pub fn is_idempotent_duplicate_status(status: &str) -> bool {
    matches!(
        status,
        "already_received" | "identical_to_an_earlier_receipt" | "identical_to_a_queued_receipt"
    )
}
pub fn is_accepted_status(status: &str) -> bool {
    status == "receipt" || is_idempotent_duplicate_status(status)
}
pub fn classify_http_status(status: u16) -> RetryDisposition {
    if status == 408 || status == 429 || (500..=599).contains(&status) {
        RetryDisposition::Retryable
    } else {
        RetryDisposition::Terminal
    }
}
pub fn is_retryable_status(status: u16) -> bool {
    classify_http_status(status) == RetryDisposition::Retryable
}
pub fn classify_transport_error(err: &reqwest::Error) -> RetryDisposition {
    if err.is_builder() {
        return RetryDisposition::Terminal;
    }
    if let Some(status) = err.status() {
        return classify_http_status(status.as_u16());
    }
    if err.is_timeout() || err.is_connect() || err.is_request() || err.is_body() {
        RetryDisposition::Retryable
    } else {
        RetryDisposition::Terminal
    }
}
pub fn backoff_delay_with_jitter(
    policy: RetryPolicy,
    attempt: usize,
    jitter_fraction: f64,
) -> Duration {
    let shift = (attempt as u32).min(20);
    let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let exp_ms = policy
        .base_delay
        .as_millis()
        .saturating_mul(factor as u128)
        .min(policy.max_delay.as_millis());
    let clamped = jitter_fraction.clamp(0.0, 1.0);
    let half = (exp_ms as f64) * 0.5;
    let delay_ms = (half + half * clamped).round() as u64;
    Duration::from_millis(delay_ms)
}
pub fn retry_with_backoff_using<T, E, F, S, J>(
    policy: RetryPolicy,
    mut attempt_fn: F,
    mut sleep_fn: S,
    mut jitter_fn: J,
) -> std::result::Result<T, E>
where
    F: FnMut(usize) -> AttemptOutcome<T, E>,
    S: FnMut(Duration),
    J: FnMut(usize) -> f64,
{
    let max_attempts = policy.max_attempts.max(1);
    for attempt in 0..max_attempts {
        match attempt_fn(attempt) {
            AttemptOutcome::Done(val) => return Ok(val),
            AttemptOutcome::Fatal(err) => return Err(err),
            AttemptOutcome::Retry(err) => {
                if attempt + 1 >= max_attempts {
                    return Err(err);
                }
                let delay = backoff_delay_with_jitter(policy, attempt, jitter_fn(attempt));
                sleep_fn(delay);
            }
        }
    }
    unreachable!("retry loop always returns on final attempt")
}
pub fn retry_with_backoff<T, E, F>(policy: RetryPolicy, attempt_fn: F) -> std::result::Result<T, E>
where
    F: FnMut(usize) -> AttemptOutcome<T, E>,
{
    retry_with_backoff_using(policy, attempt_fn, thread::sleep, |_| rand::random::<f64>())
}
pub fn parse_toolchain_pins(content: &str) -> Result<ToolchainPins> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .with_context(|| format!("malformed pin line {}: {line}", idx + 1))?;
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'');
        if key.is_empty() || val.is_empty() {
            bail!("empty key or value on pin line {}", idx + 1);
        }
        map.insert(key.to_owned(), val.to_owned());
    }
    let lean_toolchain = map
        .remove("LEAN_TOOLCHAIN")
        .context("missing LEAN_TOOLCHAIN in toolchain pins")?;
    let mathlib_rev = map
        .remove("MATHLIB_REV")
        .context("missing MATHLIB_REV in toolchain pins")?;
    let formal_conjectures_rev = map
        .remove("FORMAL_CONJECTURES_REV")
        .context("missing FORMAL_CONJECTURES_REV in toolchain pins")?;
    for (name, rev) in [
        ("MATHLIB_REV", &mathlib_rev),
        ("FORMAL_CONJECTURES_REV", &formal_conjectures_rev),
    ] {
        if rev.len() < 7 || !rev.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("invalid git revision for {name}: {rev}");
        }
    }
    let max_submit_batch = match map.remove("MAX_SUBMIT_BATCH") {
        Some(raw) => {
            let parsed: usize = raw
                .parse()
                .with_context(|| format!("invalid MAX_SUBMIT_BATCH value: {raw}"))?;
            if parsed == 0 || parsed > MAX_SUBMIT_BATCH {
                bail!("MAX_SUBMIT_BATCH ({parsed}) must be in 1..={MAX_SUBMIT_BATCH}");
            }
            parsed
        }
        None => MAX_SUBMIT_BATCH,
    };
    Ok(ToolchainPins {
        lean_toolchain,
        mathlib_rev,
        formal_conjectures_rev,
        max_submit_batch,
    })
}
pub fn load_toolchain_pins_from(path: &Path) -> Result<ToolchainPins> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("reading toolchain pins from {}", path.display()))?;
    parse_toolchain_pins(&content)
}
pub fn load_toolchain_pins() -> Result<ToolchainPins> {
    if let Some(override_path) = env::var_os("LTS_TOOLCHAIN_PINS") {
        return load_toolchain_pins_from(Path::new(&override_path));
    }
    let mut candidates = vec![
        root().join("configs/lean-toolchain.pins"),
        root().join("lts_harness/configs/lean-toolchain.pins"),
    ];
    if let Some(parent) = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent() {
        candidates.push(parent.join("configs/lean-toolchain.pins"));
    }
    for path in &candidates {
        if path.is_file() {
            return load_toolchain_pins_from(path);
        }
    }
    bail!(
        "configs/lean-toolchain.pins not found (searched: {})",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}
pub fn classify_failure(reason: &str, http_status: Option<u16>) -> FailureKind {
    let lower = reason.to_ascii_lowercase();
    let math_markers = [
        "sorryax",
        "uses 'sorry'",
        "uses `sorry`",
        "sorry_ax",
        "contains sorry",
        "admit",
        "type mismatch",
        "unsolved goals",
        "unknown identifier",
        "unknown constant",
        "failed to synthesize",
        "forbidden axiom",
        "disallowed axiom",
        "non-standard axiom",
        "kernel",
        "statement_mismatch",
        "statement mismatch",
        "signature_mismatch",
        "theorem_mismatch",
        "proof_rejected",
        "verification failed",
    ];
    if lower == "sorry" || math_markers.iter().any(|m| lower.contains(m)) {
        return FailureKind::MathematicalRejection;
    }
    if let Some(code) = http_status {
        if is_retryable_status(code) {
            return FailureKind::TransientInfra;
        }
    }
    let infra_markers = [
        "timeout",
        "timed out",
        "rate limit",
        "too many requests",
        "429",
        "500",
        "502",
        "503",
        "504",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        "internal server error",
        "connection refused",
        "connection reset",
        "broken pipe",
        "network",
        "dns",
        "temporarily unavailable",
        "transport",
        "unexpected eof",
    ];
    if infra_markers.iter().any(|m| lower.contains(m)) {
        return FailureKind::TransientInfra;
    }
    FailureKind::TerminalOther
}
pub fn quarantine_entry(
    quarantine_root: &Path,
    repo_path: &str,
    proof_bytes: &[u8],
    reason: &str,
    http_status: Option<u16>,
    ticket_path: Option<&Path>,
) -> Result<QuarantineRecord> {
    validate(repo_path)?;
    let kind = classify_failure(reason, http_status);
    let bucket_dir = quarantine_root.join(kind.as_str());
    fs::create_dir_all(&bucket_dir)?;
    let digest = sha(proof_bytes);
    let now_ms = (epoch() * 1000.0) as u64;
    let mut nonce = [0u8; 8];
    rand::rng().fill_bytes(&mut nonce);
    let nonce_hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let short_sha = &digest[..digest.len().min(16)];
    let stem = format!("{now_ms}_{short_sha}_{nonce_hex}");
    let proof_path = bucket_dir.join(format!("{stem}.lean"));
    atomic_write(&proof_path, proof_bytes)?;
    let entry_path = bucket_dir.join(format!("{stem}.json"));
    let payload = json!({
        "ts": epoch() as u64,
        "repo_path": repo_path,
        "sha256": digest,
        "failure_kind": kind.as_str(),
        "retryable": kind.is_retryable(),
        "http_status": http_status,
        "reason": reason,
        "proof_file": proof_path.display().to_string(),
    });
    atomic_write(&entry_path, &serde_json::to_vec_pretty(&payload)?)?;
    if let Some(ticket) = ticket_path {
        if ticket.exists() {
            fs::remove_file(ticket)?;
        }
    }
    Ok(QuarantineRecord {
        repo_path: repo_path.to_owned(),
        sha256: digest,
        kind,
        reason: reason.to_owned(),
        http_status,
        entry_path,
    })
}
pub fn extract_problem_id(repo_path: &str) -> Result<String> {
    validate(repo_path)?;
    let file = repo_path
        .rsplit('/')
        .next()
        .context("missing file name in repository path")?;
    let stem = file
        .strip_suffix(".lean")
        .context("repository path must end with .lean")?;
    Ok(stem.to_owned())
}
pub fn root_problem_id(problem_id: &str) -> &str {
    let bytes = problem_id.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i] == b'.' && bytes[i + 1] == b'R' && bytes[i + 2].is_ascii_digit() {
            return &problem_id[..i];
        }
    }
    problem_id
}
pub fn parse_solved_ids(payload: &Value) -> HashSet<String> {
    let mut solved = HashSet::new();
    let list = payload["solved"]
        .as_array()
        .or_else(|| payload["items"].as_array())
        .or_else(|| payload.as_array());
    for entry in list.into_iter().flatten() {
        if let Some(s) = entry.as_str() {
            if !s.is_empty() {
                solved.insert(s.to_owned());
            }
        } else if let Some(id) = entry["problem_id"]
            .as_str()
            .or_else(|| entry["id"].as_str())
        {
            if !id.is_empty() {
                solved.insert(id.to_owned());
            }
        }
    }
    solved
}
pub fn load_accepted_receipts(tsv_path: &Path) -> Result<HashSet<(String, String)>> {
    let bytes = match fs::read(tsv_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e.into()),
    };
    let content = String::from_utf8_lossy(&bytes);
    Ok(content
        .lines()
        .filter_map(|l| {
            let p: Vec<_> = l.split('\t').collect();
            if p.len() >= 7
                && !p[4].is_empty()
                && !p[5].is_empty()
                && is_accepted_status(p[6])
            {
                Some((p[4].to_owned(), p[5].to_owned()))
            } else {
                None
            }
        })
        .collect())
}
pub fn filter_open_items(
    items: Vec<SubmitItem>,
    solved_ids: &HashSet<String>,
    accepted_receipts: &HashSet<(String, String)>,
) -> Vec<SubmitItem> {
    items
        .into_iter()
        .filter(|item| {
            if accepted_receipts.contains(&(item.path.clone(), sha(item.data.as_bytes()))) {
                return false;
            }
            if let Ok(pid) = extract_problem_id(&item.path) {
                if solved_ids.contains(&pid) || solved_ids.contains(root_problem_id(&pid)) {
                    return false;
                }
            }
            true
        })
        .collect()
}
fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}
fn key() -> PathBuf {
    env::var_os("OMA_SSH_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".ssh/id_ed25519"))
}
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
fn append(path: &Path, line: &str) -> Result<()> {
    let mut data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    if !data.is_empty() && !data.ends_with(b"\n") {
        data.push(b'\n');
    }
    data.extend_from_slice(line.as_bytes());
    data.push(b'\n');
    atomic_write(path, &data)?;
    Ok(())
}
fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
fn cell(value: &Value) -> Result<String> {
    let s = text(value);
    if s.contains(['\t', '\r', '\n']) { bail!("invalid delimiter in receipt field") }
    Ok(s)
}
fn open_lock_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening lock file {}", path.display()))
}
fn lock(path: &Path) -> Result<File> {
    let f = open_lock_file(path)?;
    FileExt::lock_exclusive(&f)
        .with_context(|| format!("acquiring exclusive lock on {}", path.display()))?;
    Ok(f)
}
pub fn try_lock_ledger(receipts_dir: &Path) -> Result<File> {
    fs::create_dir_all(receipts_dir)?;
    let lock_path = receipts_dir.join(LEDGER_LOCK_FILE);
    let f = open_lock_file(&lock_path)?;
    FileExt::try_lock_exclusive(&f)
        .with_context(|| format!("ledger lock contended: {}", lock_path.display()))?;
    Ok(f)
}
fn strip_lean_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut block_depth = 0usize;
    let mut in_line_comment = false;

    while i < bytes.len() {
        if in_line_comment {
            if bytes[i] == b'\n' {
                in_line_comment = false;
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'-' {
                block_depth += 1;
                i += 2;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                continue;
            }
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'-' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if let Some(ch) = src[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}
pub fn pre_submission_check(repo_path: &str, content: &str) -> Result<()> {
    validate(repo_path)?;
    if repo_path.starts_with("statements/") {
        bail!("pre-submission check accepts proofs/ or reductions/ paths only");
    }
    if content.len() < 40 {
        bail!(
            "proof content too short ({} bytes < 40 minimum)",
            content.len()
        );
    }
    let code = strip_lean_comments(content);
    let forbidden = Regex::new(r"\b(sorry|admit|sorryAx)\b")?;
    let custom_axiom = Regex::new(r"(?m)^\s*axiom\b")?;
    if forbidden.is_match(&code) {
        bail!("proof contains forbidden placeholder or axiom (sorry/admit/sorryAx)");
    }
    if custom_axiom.is_match(&code) {
        bail!("proof declares a custom axiom");
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitItem {
    pub path: String,
    pub data: String,
    pub pr: u64,
}
type Item = SubmitItem;

fn done() -> HashSet<(String, String)> {
    load_accepted_receipts(&receipts().join("receipts.tsv")).unwrap_or_default()
}
pub fn build_submission_manifest(
    items: &[SubmitItem],
    model: &str,
    timestamp: &str,
    nonce: &str,
) -> Result<(String, BTreeMap<String, String>)> {
    validate_batch_size(items.len())?;
    let mut ordered = items.to_vec();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));
    let mut manifest = format!(
        "lefttosolve submission v1\nhandle faddat\nagent antigravity\nmodel {model}\ntime {timestamp}\nnonce {nonce}\nconsent I publish these files under the Apache License 2.0, as when opening a pull request to lefttosolve2/open-math-agents (consent v1)\n"
    );
    let mut files = BTreeMap::new();
    for i in &ordered {
        validate(&i.path)?;
        if files.insert(i.path.clone(), i.data.clone()).is_some() {
            bail!("duplicate path: {}", i.path)
        }
        let mut blob = sha1::Sha1::new();
        blob.update(format!("blob {}\0", i.data.len()));
        blob.update(i.data.as_bytes());
        let blob_hex: String = blob
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        manifest.push_str(&format!(
            "file {} {} {}\n",
            i.path,
            blob_hex,
            sha(i.data.as_bytes())
        ));
    }
    Ok((manifest, files))
}
pub fn record_receipt_rows(
    receipts_dir: &Path,
    now: u64,
    items: &[SubmitItem],
    out: &Value,
) -> Result<usize> {
    let _guard = try_lock_ledger(receipts_dir)?;
    record_receipt_rows_unlocked(receipts_dir, now, items, out)
}
fn record_receipt_rows_unlocked(
    receipts_dir: &Path,
    now: u64,
    items: &[SubmitItem],
    out: &Value,
) -> Result<usize> {
    let tsv = receipts_dir.join("receipts.tsv");
    if !tsv.exists() || fs::metadata(&tsv).map(|m| m.len() == 0).unwrap_or(false) {
        append(&tsv, RECEIPTS_HEADER)?;
    }
    if out["ok"] != true {
        return Ok(0);
    }
    let existing_bytes = match fs::read(&tsv) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let existing_text = String::from_utf8_lossy(&existing_bytes);
    let existing_lines: HashSet<String> = existing_text.lines().map(str::to_owned).collect();
    let mut existing_accepted: HashSet<(String, String)> = HashSet::new();
    let mut existing_receipt_keys: HashSet<(String, String, String, String)> = HashSet::new();
    for line in existing_text.lines() {
        let p: Vec<_> = line.split('\t').collect();
        if p.len() >= 8 {
            if is_accepted_status(p[6]) {
                existing_accepted.insert((p[4].to_owned(), p[5].to_owned()));
            }
            existing_receipt_keys.insert((
                p[1].to_owned(),
                p[4].to_owned(),
                p[5].to_owned(),
                p[7].to_owned(),
            ));
        }
    }
    let submission = cell(&out["submission"])?;
    let mode = cell(&out["mode"])?;
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for (field, seq_key) in [("receipts", "seq"), ("rejected", "receipt")] {
        for r in out[field].as_array().into_iter().flatten() {
            let p = r["path"].as_str().context("receipt path must be a string")?;
            validate(p)?;
            let it = items
                .iter()
                .find(|i| i.path == p)
                .context("response contains an unsubmitted path")?;
            if !seen.insert(p) {
                bail!("response contains duplicate path: {p}")
            }
            let status = if field == "receipts" {
                "receipt".into()
            } else {
                cell(&r["reason"])?
            };
            let digest = sha(it.data.as_bytes());
            let seq_val = cell(&r[seq_key])?;
            let pair_key = (p.to_owned(), digest.clone());
            if is_idempotent_duplicate_status(&status) && existing_accepted.contains(&pair_key) {
                continue;
            }
            let receipt_key = (
                submission.clone(),
                p.to_owned(),
                digest.clone(),
                seq_val.clone(),
            );
            if existing_receipt_keys.contains(&receipt_key) {
                continue;
            }
            let row = format!(
                "{now}\t{submission}\t{mode}\t{}\t{p}\t{digest}\t{status}\t{seq_val}",
                it.pr
            );
            if existing_lines.contains(&row) {
                continue;
            }
            if is_accepted_status(&status) {
                existing_accepted.insert(pair_key);
            }
            existing_receipt_keys.insert(receipt_key);
            lines.push(row);
        }
    }
    let added = lines.len();
    if !lines.is_empty() {
        append(&tsv, &lines.join("\n"))?;
    }
    Ok(added)
}
fn submit(items: &[Item], model: &str) -> Result<(u16, Value)> {
    validate_batch_size(items.len())?;
    let mut nonce = [0u8; 16];
    rand::rng().fill_bytes(&mut nonce);
    let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let (manifest, files) = build_submission_manifest(items, model, &ts, &nonce)?;
    let temp = tempfile::tempdir()?;
    let mp = temp.path().join("manifest");
    fs::write(&mp, &manifest)?;
    let mut signer = Command::new("ssh-keygen");
    signer
        .args(["-Y", "sign", "-q", "-f"])
        .arg(key())
        .args(["-n", "lefttosolve-submit"])
        .arg(&mp)
        .stdin(Stdio::null());
    let (sign_rc, _, sign_err) = run(signer, 60)?;
    if sign_rc != 0 {
        bail!("ssh-keygen signing failed: {sign_err}")
    }
    let sig = fs::read_to_string(mp.with_extension("sig"))?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let body = json!({"manifest": manifest, "signature": sig, "files": files});
    enum SubmitError {
        Http(u16, Value),
        Transport(anyhow::Error),
    }
    let (code, out) = match retry_with_backoff(RetryPolicy::default(), |_| {
        match client
            .post("https://lefttosolve.com/api/submit")
            .header("User-Agent", "oma-site-submit/1.0")
            .json(&body)
            .send()
        {
            Err(e) => {
                if classify_transport_error(&e) == RetryDisposition::Retryable {
                    AttemptOutcome::Retry(SubmitError::Transport(e.into()))
                } else {
                    AttemptOutcome::Fatal(SubmitError::Transport(e.into()))
                }
            }
            Ok(response) => {
                let code = response.status().as_u16();
                let raw = match response.text() {
                    Ok(raw) => raw,
                    Err(e) => {
                        return if classify_transport_error(&e) == RetryDisposition::Retryable {
                            AttemptOutcome::Retry(SubmitError::Transport(e.into()))
                        } else {
                            AttemptOutcome::Fatal(SubmitError::Transport(e.into()))
                        };
                    }
                };
                let out: Value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
                if is_retryable_status(code) {
                    AttemptOutcome::Retry(SubmitError::Http(code, out))
                } else {
                    AttemptOutcome::Done((code, out))
                }
            }
        }
    }) {
        Ok(res) => res,
        Err(SubmitError::Http(code, out)) => (code, out),
        Err(SubmitError::Transport(e)) => return Err(e),
    };
    let receipts_dir = receipts();
    fs::create_dir_all(&receipts_dir)?;
    let _guard = lock(&receipts_dir.join(LEDGER_LOCK_FILE))?;
    let now = epoch() as u64;
    let transactions = receipts_dir.join("transactions");
    fs::create_dir_all(&transactions)?;
    let metadata: Vec<_> = items
        .iter()
        .map(|i| json!({"path":i.path,"pr":i.pr,"sha256":sha(i.data.as_bytes())}))
        .collect();
    atomic_write(
        &transactions.join(format!("{now}_{nonce}.json")),
        &serde_json::to_vec(
            &json!({"ts":now,"code":code,"manifest":manifest,"signature":sig,"response":out,"files":metadata}),
        )?,
    )?;
    append(
        &receipts_dir.join("raw_responses.jsonl"),
        &json!({"ts":now,"code":code,"submission":out["submission"],"mode":out["mode"],"manifest":manifest,"signature":sig,"response":out}).to_string(),
    )?;
    let tsv = receipts_dir.join("receipts.tsv");
    if !tsv.exists() {
        append(&tsv, RECEIPTS_HEADER)?;
    }
    if code == 200 && out["ok"] == true {
        let _ = record_receipt_rows_unlocked(&receipts_dir, now, items, &out)?;
    }
    Ok((code, out))
}
fn one(path: &str, file: &str) -> Result<Item> {
    validate(path)?;
    Ok(Item {
        path: path.into(),
        data: fs::read_to_string(file).with_context(|| format!("reading {file}"))?,
        pr: 0,
    })
}
pub fn submit_files(args: &[String]) -> Result<()> {
    validate_batch_size(args.len())?;
    let mut items = vec![];
    for arg in args {
        let (p, f) = arg
            .split_once('=')
            .context("expected repo_path=local_path")?;
        items.push(one(p, f)?);
    }
    let (code, out) = submit(&items, "gemini-4-hydrogen")?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    if code != 200 || out["ok"] != true {
        bail!("HTTP {code}: submission unsuccessful")
    };
    Ok(())
}
pub fn chunk_batches(
    items: Vec<SubmitItem>,
    max_per_batch: usize,
    max_bytes: usize,
) -> Vec<Vec<SubmitItem>> {
    let cap = max_per_batch.clamp(1, MAX_SUBMIT_BATCH);
    let mut batch = vec![];
    let mut bytes = 0;
    let mut groups = vec![];
    for item in items {
        if !batch.is_empty() && (batch.len() >= cap || bytes + item.data.len() > max_bytes) {
            groups.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes += item.data.len();
        batch.push(item);
    }
    if !batch.is_empty() {
        groups.push(batch);
    }
    groups
}
fn batches(items: Vec<Item>, model: &str) -> Result<()> {
    let groups = chunk_batches(items, 40, 5_500_000);
    let n = groups.len();
    let policy = RetryPolicy {
        max_attempts: 4,
        base_delay: Duration::from_secs(60),
        max_delay: Duration::from_secs(300),
    };
    for (idx, b) in groups.into_iter().enumerate() {
        let (code, out) = retry_with_backoff(policy, |_| match submit(&b, model) {
            Ok((code, _out)) if is_retryable_status(code) => {
                AttemptOutcome::Retry(anyhow::anyhow!("HTTP {code}: transient server error"))
            }
            Ok((code, out)) => AttemptOutcome::Done((code, out)),
            Err(e) => AttemptOutcome::Fatal(e),
        })?;
        println!("Batch {}/{} HTTP {}: {}", idx + 1, n, code, out);
        if code != 200 || out["ok"] != true {
            bail!("batch rejected; remaining batches preserved on disk")
        }
        if idx + 1 < n {
            thread::sleep(Duration::from_secs(65))
        }
    }
    Ok(())
}
pub fn submit_all() -> Result<()> {
    let main = env::var_os("LTS_MAIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("ipfs_cid_audit/upstream_main"));
    let dirs: Vec<PathBuf> = env::var_os("LTS_SOURCE_DIRS")
        .map(|v| env::split_paths(&v).collect())
        .unwrap_or_else(|| {
            [
                "watch/prefiled",
                "watch/backlog",
                "watch/grok",
                "watch/unsent_o16",
                "work_o18/proofs",
                "work_agy/dz_collab",
            ]
            .iter()
            .map(|d| root().join(d))
            .collect()
        });
    let done = done();
    let mut candidates: BTreeMap<String, Item> = BTreeMap::new();
    let red = Regex::new(r"\.R\d+$")?;
    let hyp = Regex::new(r"^(.+\.R\d+)\.H\d+$")?;
    let sorry = Regex::new(r"\b(sorry|admit)\b")?;
    for dir in dirs {
        for entry in walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let name = entry.file_name().to_string_lossy();
            let Some(id) = name.strip_suffix(".lean") else {
                continue;
            };
            let rel = format!(
                "{}/{}",
                if red.is_match(id) {
                    "reductions"
                } else {
                    "proofs"
                },
                name
            );
            if !valid(&rel) || main.join(&rel).exists() {
                continue;
            }
            let base = if rel.starts_with("reductions/") {
                red.replace(id, "").into_owned()
            } else {
                id.to_string()
            };
            let prereq = if let Some(c) = hyp.captures(&base) {
                format!("reductions/{}.lean", &c[1])
            } else {
                format!("statements/{base}.lean")
            };
            if !main.join(prereq).exists() {
                continue;
            }
            let Ok(data) = fs::read_to_string(entry.path()) else {
                continue;
            };
            if data.len() < 40
                || data
                    .lines()
                    .any(|l| sorry.is_match(l.split("--").next().unwrap_or("")))
                || done.contains(&(rel.clone(), sha(data.as_bytes())))
            {
                continue;
            }
            if candidates
                .get(&rel)
                .map(|i| i.data.len() <= data.len())
                .unwrap_or(false)
            {
                continue;
            }
            candidates.insert(
                rel.clone(),
                Item {
                    path: rel,
                    data,
                    pr: 0,
                },
            );
        }
    }
    println!("Eligible local files: {}", candidates.len());
    batches(candidates.into_values().collect(), "claude-opus-and-gemini")
}
pub fn submit_open() -> Result<()> {
    let snapshot: Value =
        serde_json::from_slice(&fs::read(receipts().join("open_prs_snapshot.json"))?)?;
    let exported = env::var_os("LTS_PR_EXPORT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| receipts().join("pr_exports"));
    let mut items: BTreeMap<String, Item> = BTreeMap::new();
    let done = done();
    for pr in snapshot.as_array().context("snapshot must be an array")? {
        let num = pr["number"].as_u64().context("missing PR number")?;
        for path in pr["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            validate(path)?;
            let local = exported.join(num.to_string()).join(path);
            let data = fs::read_to_string(&local).with_context(|| {
                format!(
                    "exported PR file missing: {} (no GitHub access is performed)",
                    local.display()
                )
            })?;
            if items.get(path).map(|i| i.pr >= num).unwrap_or(false) {
                continue;
            }
            items.insert(
                path.into(),
                Item {
                    path: path.into(),
                    data,
                    pr: num,
                },
            );
        }
    }
    let pending = items
        .into_values()
        .filter(|i| !done.contains(&(i.path.clone(), sha(i.data.as_bytes()))))
        .collect();
    batches(pending, "gemini-4-neon")
}
pub fn fetch_rel(rel: &str) -> Result<String> {
    validate(rel)?;
    let dest = repo().join(rel);
    if dest.is_file() {
        return Ok(fs::read_to_string(dest)?);
    }
    let cache = env::var_os("LTS_CACHE_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("work_agy"));
    let data = fs::read_to_string(cache.join(rel)).with_context(|| {
        format!("{rel} unavailable locally; populate OMA_REPO or LTS_CACHE_REPO")
    })?;
    let parent = dest.parent().context("destination path has no parent")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(data.as_bytes())?;
    tmp.persist(dest)?;
    Ok(data)
}
pub fn fetch(args: &[String]) -> Result<()> {
    for pid in args {
        let rel = if pid.starts_with("statements/")
            || pid.starts_with("reductions/")
            || pid.starts_with("proofs/")
        {
            if pid.ends_with(".lean") {
                pid.clone()
            } else {
                format!("{pid}.lean")
            }
        } else if let Some((_, after_r)) = pid.rsplit_once(".R") {
            let id = if after_r.contains(".H") {
                pid.rsplit_once(".H").map(|(head, _)| head).unwrap_or(pid)
            } else {
                pid
            };
            format!("reductions/{id}.lean")
        } else {
            format!("statements/{pid}.lean")
        };
        println!("=== {pid} ===\n{}", fetch_rel(&rel)?);
    }
    Ok(())
}
fn slot(remote: bool) -> Result<(File, usize, PathBuf)> {
    let slots = repo().join(".oma/slots");
    let n = if remote { 6 } else { 2 };
    loop {
        let mut any = false;
        for i in 0..n {
            let fc = slots.join(format!("fc_{i}"));
            if !remote && !fc.is_dir() {
                continue;
            }
            any = true;
            let p = env::temp_dir().join(if remote {
                format!("onnig_remote_slot_{i}.lock")
            } else {
                format!("oma_live_slot_{i}.lock")
            });
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(p)?;
            if f.try_lock_exclusive().is_ok() {
                return Ok((f, i, fc));
            }
        }
        if !any {
            return Ok((
                lock(&env::temp_dir().join("oma_live_check.lock"))?,
                0,
                repo().join(".oma/formal-conjectures"),
            ));
        }
        thread::sleep(Duration::from_millis(500));
    }
}
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pgid) = libc::pid_t::try_from(pid) {
        if pgid > 0 {
            // SAFETY: `pgid` is strictly positive (`> 0`), so `-pgid` is strictly negative
            // (never `0` or `-1`), targeting only the dedicated process group created via
            // `CommandExt::process_group(0)` for this child. `libc::kill` has no Rust
            // aliasing or memory-safety preconditions beyond valid scalar FFI arguments.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}
fn run(mut cmd: Command, seconds: u64) -> Result<(i32, String, String)> {
    let out = tempfile::tempfile()?;
    let err = tempfile::tempfile()?;
    cmd.stdout(out.try_clone()?).stderr(err.try_clone()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > Duration::from_secs(seconds) {
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            bail!("command timed out after {seconds}s")
        };
        thread::sleep(Duration::from_millis(100));
    };
    #[cfg(unix)]
    kill_process_group(child.id());
    use std::io::{Seek, SeekFrom};
    let mut out = out;
    let mut err = err;
    out.seek(SeekFrom::Start(0))?;
    err.seek(SeekFrom::Start(0))?;
    let mut ob = vec![];
    let mut eb = vec![];
    out.read_to_end(&mut ob)?;
    err.read_to_end(&mut eb)?;
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&ob).into(),
        String::from_utf8_lossy(&eb).into(),
    ))
}
fn prereqs(path: &str) -> Result<Vec<String>> {
    let base = path
        .rsplit('/')
        .next()
        .context("empty repository path")?
        .trim_end_matches(".lean");
    let mut parts = base.split(".R");
    let root = parts.next().context("missing root problem id")?;
    let mut rels = vec![format!("statements/{root}.lean")];
    let mut acc = root.to_string();
    for part in parts {
        if let Some((n, _)) = part.split_once(".H") {
            rels.push(format!("reductions/{acc}.R{n}.lean"));
            acc = format!("{acc}.R{part}");
        } else {
            break;
        }
    }
    for rel in &rels {
        fetch_rel(rel)?;
    }
    Ok(rels)
}
struct Restore {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}
impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(data) = &self.previous {
            if let Err(e) = atomic_write(&self.path, data) {
                eprintln!("failed to restore staged file {}: {e:#}", self.path.display());
            }
        } else {
            let _ = fs::remove_file(&self.path);
        }
    }
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn ssh() -> Command {
    let mut c = Command::new("ssh");
    c.arg("-i")
        .arg(key())
        .args([
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=6",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=4",
        ])
        .arg("-o")
        .arg(format!(
            "UserKnownHostsFile={}",
            env::var("LTS_KNOWN_HOSTS")
                .unwrap_or_else(|_| repo().join(".onnig_known_hosts").display().to_string())
        ));
    c.arg(env::var("LTS_REMOTE_HOST").unwrap_or_else(|_| "onnig@192.168.18.214".into()));
    c
}
pub fn check(args: &[String], remote: bool) -> Result<()> {
    if args.len() != 2 {
        bail!(
            "Usage: {} <proofs/id.lean|reductions/id.lean> <local_file.lean>",
            if remote {
                "remote_check_and_submit"
            } else {
                "check_and_submit"
            }
        )
    }
    let path = &args[0];
    validate(path)?;
    if path.starts_with("statements/") { bail!("checker accepts proofs/ or reductions/ paths only") }
    let local = fs::canonicalize(&args[1])?;
    let data = fs::read(&local)?;
    let prereqs = prereqs(path)?;
    let (_slot, index, fc) = slot(remote)?;
    let _stage_lock =
        lock(&env::temp_dir().join(format!("oma_stage_{}.lock", sha(path.as_bytes()))))?;
    let (rc, out, err, verdict) = if remote {
        let mut uploads = prereqs;
        uploads.push(path.clone());
        for rel in uploads {
            let bytes = if rel == *path {
                data.clone()
            } else {
                fs::read(repo().join(&rel))?
            };
            let top_dir = rel
                .split('/')
                .next()
                .context("missing top-level directory in repository path")?;
            let mut c = ssh();
            c.arg(format!(
                "mkdir -p \"$HOME/oma_live/{top_dir}\" && cat > \"$HOME/oma_live/{rel}\""
            ));
            let mut input = tempfile::tempfile()?;
            input.write_all(&bytes)?;
            use std::io::{Seek, SeekFrom};
            input.seek(SeekFrom::Start(0))?;
            c.stdin(input);
            let (rc, _, err) = run(c, 30)?;
            if rc != 0 {
                bail!("remote upload failed: {err}")
            }
        }
        let script=format!("set -u\nexport PATH=\"$HOME/.elan/bin:$PATH\"\ncd \"$HOME/oma_live\" || exit 1\nREPO_PATH={}\nVERDICT=\"/tmp/oma_verdict_$$.json\"\ntrap 'rm -f \"$VERDICT\"' EXIT\nOMA_FC=\"$HOME/oma_work/slots/fc_{index}\" timeout -k 10 540 ./tools/check.sh \"$REPO_PATH\" \"$VERDICT\"\nRC=$?\necho '===VERDICT_BEGIN==='\ncat \"$VERDICT\" 2>/dev/null || echo '{{}}'\necho '\n===VERDICT_END==='\nexit $RC",quote(path));
        let mut c = ssh();
        let marker = format!("{:032x}", rand::random::<u128>());
        let begin = format!("===VERDICT_BEGIN_{marker}===");
        let end = format!("===VERDICT_END_{marker}===");
        c.arg(script.replace("===VERDICT_BEGIN===", &begin).replace("===VERDICT_END===", &end));
        let (rc, out, err) = run(c, 600)?;
        let v = out
            .rsplit_once(&begin)
            .and_then(|(_, s)| s.split_once(&end).map(|(json, _)| json))
            .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
            .unwrap_or(json!({}));
        (rc, out, err, v)
    } else {
        let staged = repo().join(path);
        let staged_parent = staged.parent().context("staged path has no parent")?;
        fs::create_dir_all(staged_parent)?;
        let base = fs::canonicalize(repo())?;
        if !fs::canonicalize(staged_parent)?.starts_with(&base) {
            bail!("staging directory escapes repository")
        }
        if fs::symlink_metadata(&staged).map(|m|m.file_type().is_symlink()).unwrap_or(false) {
            bail!("refusing to stage over a symlink")
        }
        let _restore = Restore {
            path: staged.clone(),
            previous: match fs::read(&staged) {
                Ok(data) => Some(data),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
        };
        atomic_write(&staged, &data)?;
        let temp = tempfile::tempdir()?;
        let verdict = temp.path().join("verdict.json");
        let mut c = Command::new("./tools/check.sh");
        c.current_dir(repo())
            .arg(path)
            .arg(&verdict)
            .env("OMA_FC", fc)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    home().join(".elan/bin").display(),
                    env::var("PATH").unwrap_or_default()
                ),
            );
        let (rc, out, err) = run(c, 300)?;
        let v = fs::read(&verdict)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(json!({}));
        (rc, out, err, v)
    };
    println!(
        "CHECK_RC: {rc}\nVERDICT: {}",
        serde_json::to_string_pretty(&verdict)?
    );
    if rc != 0 || !verdict.is_object() || verdict["verdict"] != "accepted" {
        eprintln!(
            "STDOUT: {}\nSTDERR: {}",
            out.chars()
                .rev()
                .take(1500)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>(),
            err.chars()
                .rev()
                .take(1500)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        );
        bail!("verification failed")
    }
    drop(_stage_lock);
    drop(_slot);
    let temp = tempfile::tempdir()?;
    let verified = temp.path().join("verified.lean");
    fs::write(&verified, data)?;
    enqueue(path, &verified)
}
fn enqueue(path: &str, local: &Path) -> Result<()> {
    validate(path)?;
    let data = fs::read(local)?;
    if done().contains(&(path.into(), sha(&data))) {
        println!("SKIP_ALREADY_RECEIPTED: {path}");
        return Ok(());
    }
    let dir = repo().join("submit_queue");
    fs::create_dir_all(&dir)?;
    let id = format!(
        "{}_{}_{}",
        (epoch() * 1000.) as u64,
        std::process::id(),
        sha(&data)
    );
    let proof = dir.join(format!("{id}.lean"));
    atomic_write(&proof, &data)?;
    let ticket = dir.join(format!("{id}.json"));
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut tmp, &json!({"repo_path":path,"local_file":proof}))?;
    tmp.as_file().sync_all()?;
    tmp.persist(&ticket)?;
    File::open(&dir)?.sync_all()?;
    while ticket.exists() {
        let guard = lock(&env::temp_dir().join("oma_live_submit.lock"))?;
        if !ticket.exists() {
            break;
        }
        let ts = env::temp_dir().join("oma_live_last_post.ts");
        let last = fs::read_to_string(&ts)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(0.);
        let wait = 65. - (epoch() - last);
        if wait > 0. {
            drop(guard);
            thread::sleep(Duration::from_secs_f64(wait.min(5.)));
            continue;
        }
        let mut paths: Vec<_> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map(|e| e == "json").unwrap_or(false))
            .collect();
        paths.sort();
        let mut chosen = vec![];
        let mut seen = HashSet::new();
        for t in paths {
            let v: Value = serde_json::from_slice(&fs::read(&t)?)?;
            let p = v["repo_path"].as_str().context("invalid queue path")?;
            let f = v["local_file"]
                .as_str()
                .context("invalid queue local file")?;
            if seen.insert(p.to_string()) {
                chosen.push((t, one(p, f)?));
            }
            if chosen.len() >= 50usize.min(MAX_SUBMIT_BATCH) {
                break;
            }
        }
        atomic_write(&ts, epoch().to_string().as_bytes())?;
        let items: Vec<_> = chosen.iter().map(|(_, i)| i.clone()).collect();
        let included_own_ticket = chosen.iter().any(|(t, _)| t == &ticket);
        let (code, out) = submit(&items, "gemini-4-hydrogen")?;
        println!("BATCH_SUBMIT ({} files): {out}", items.len());
        if is_retryable_status(code) {
            drop(guard);
            thread::sleep(Duration::from_secs(30));
            continue;
        }
        if code != 200 || out["ok"] != true {
            bail!("HTTP {code}: queued files retained")
        }
        let mut rejected_reasons: BTreeMap<String, String> = BTreeMap::new();
        for r in out["rejected"].as_array().into_iter().flatten() {
            if let Some(p) = r["path"].as_str() {
                let reason = text(&r["reason"]);
                rejected_reasons.insert(p.to_owned(), reason);
            }
        }
        let acknowledged: HashSet<String> = ["receipts", "rejected"]
            .iter()
            .flat_map(|field| out[*field].as_array().into_iter().flatten())
            .filter_map(|v| v["path"].as_str().map(str::to_owned))
            .collect();
        let quarantine_dir = repo().join("submit_queue_quarantine");
        for (t, i) in chosen {
            if let Some(reason) = rejected_reasons.get(&i.path) {
                if !is_accepted_status(reason) {
                    quarantine_entry(
                        &quarantine_dir,
                        &i.path,
                        i.data.as_bytes(),
                        reason,
                        Some(code),
                        Some(&t),
                    )?;
                    continue;
                }
            }
            if acknowledged.contains(&i.path) {
                fs::remove_file(t)?;
            }
        }
        if included_own_ticket && !acknowledged.contains(path) && ticket.exists() {
            bail!("submission omitted queued path; ticket retained")
        }
    }
    let status = fs::read_to_string(receipts().join("receipts.tsv"))?;
    if let Some(line) = status
        .lines()
        .rev()
        .find(|l| l.split('\t').nth(4) == Some(path) && l.split('\t').nth(5) == Some(sha(&data).as_str()))
    {
        println!("RECEIPT_CONFIRMED: {line}");
        if !done().contains(&(path.into(), sha(&data))) {
            bail!("submission was rejected")
        }
    } else { bail!("queue ticket disappeared without matching receipt") }
    Ok(())
}
pub fn flush(args: &[String]) -> Result<()> {
    if args.len() != 2 {
        bail!("Usage: flush_submit_queue <repo_path> <local_file>")
    }
    enqueue(&args[0], Path::new(&args[1]))
}
pub fn entry(name: &str) {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{name}: Rust Left to Solve helper. submit_files: repo_path=local_file ...; fetch_stmt: id ...; check_and_submit, remote_check_and_submit, flush_submit_queue: repo_path local_file. Environment: LTS_ROOT, OMA_REPO, LTS_RECEIPTS_DIR, OMA_SSH_KEY. See README.md.");
        return;
    }
    let result = match name {
        "submit_files" => submit_files(&args),
        "submit_all_local_to_lts" => submit_all(),
        "submit_open_prs_to_lts" => submit_open(),
        "fetch_stmt" => fetch(&args),
        "check_and_submit" => check(&args, false),
        "remote_check_and_submit" => check(&args, true),
        "flush_submit_queue" => flush(&args),
        _ => unreachable!(),
    };
    if let Err(e) = result {
        eprintln!("{e:#}");
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(name: &str, body: &str) -> SubmitItem {
        SubmitItem {
            path: format!("proofs/{name}.lean"),
            data: body.to_owned(),
            pr: 0,
        }
    }

    #[test]
    fn batch_cap_rejects_empty_and_over_200() {
        assert_eq!(MAX_SUBMIT_BATCH, 200);
        assert!(validate_batch_size(0).is_err());
        assert!(validate_batch_size(1).is_ok());
        assert!(validate_batch_size(MAX_SUBMIT_BATCH).is_ok());
        let err = validate_batch_size(MAX_SUBMIT_BATCH + 1).unwrap_err();
        assert!(
            err.to_string().contains("200"),
            "error should mention 200: {err}"
        );
    }

    #[test]
    fn build_submission_manifest_enforces_batch_cap_and_duplicates() {
        let ok_items: Vec<SubmitItem> = (0..MAX_SUBMIT_BATCH)
            .map(|i| sample_item(&format!("mo-{i}-c2"), "theorem t : True := trivial\n"))
            .collect();
        let (manifest, files) =
            build_submission_manifest(&ok_items, "test-model", "2027-01-01T00:00:00Z", "deadbeef")
                .expect("200 items should succeed");
        assert_eq!(files.len(), MAX_SUBMIT_BATCH);
        assert!(manifest.contains("file proofs/mo-0-c2.lean "));

        let mut too_many = ok_items;
        too_many.push(sample_item("mo-200-c2", "theorem t : True := trivial\n"));
        let err = build_submission_manifest(
            &too_many,
            "test-model",
            "2027-01-01T00:00:00Z",
            "deadbeef",
        )
        .unwrap_err();
        assert!(err.to_string().contains("MAX_SUBMIT_BATCH"));

        let dups = vec![
            sample_item("mo-1-c2", "theorem a : True := trivial\n"),
            sample_item("mo-1-c2", "theorem b : True := trivial\n"),
        ];
        assert!(build_submission_manifest(
            &dups,
            "test-model",
            "2027-01-01T00:00:00Z",
            "deadbeef"
        )
        .is_err());
    }

    #[test]
    fn submit_files_rejects_over_200_before_io_or_network() {
        let args: Vec<String> = (0..=MAX_SUBMIT_BATCH)
            .map(|i| format!("proofs/mo-{i}-c2.lean=/nonexistent/file_{i}.lean"))
            .collect();
        let err = submit_files(&args).unwrap_err();
        assert!(err.to_string().contains("MAX_SUBMIT_BATCH"));
    }

    #[test]
    fn chunk_batches_clamps_to_max_submit_batch() {
        let items: Vec<SubmitItem> = (0..250)
            .map(|i| sample_item(&format!("mo-{i}-c2"), "theorem t : True := trivial\n"))
            .collect();
        let chunks = chunk_batches(items, 500, 100_000_000);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), MAX_SUBMIT_BATCH);
        assert_eq!(chunks[1].len(), 50);
    }

    #[test]
    fn open_status_filtering_against_mock_api_solved_and_receipts_tsv() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tsv = dir.path().join("receipts.tsv");

        let proof_receipted = "theorem p1 : True := trivial\n";
        let proof_already = "theorem p2 : True := trivial\n";
        let proof_queued_dup = "theorem p3 : True := trivial\n";
        let proof_math_rejected = "theorem p4 : True := by sorry\n";
        let proof_updated = "theorem p5 : True := trivial -- updated\n";
        let proof_open = "theorem p6 : True := trivial\n";

        let rows = [
            RECEIPTS_HEADER.to_owned(),
            format!(
                "1700000001\tsub1\tlive\t0\tproofs/mo-receipted.lean\t{}\treceipt\t101",
                sha256_hex(proof_receipted.as_bytes())
            ),
            format!(
                "1700000002\tsub2\tlive\t0\tproofs/mo-already.lean\t{}\talready_received\t102",
                sha256_hex(proof_already.as_bytes())
            ),
            format!(
                "1700000003\tsub3\tlive\t0\tproofs/mo-queued.lean\t{}\tidentical_to_a_queued_receipt\t103",
                sha256_hex(proof_queued_dup.as_bytes())
            ),
            format!(
                "1700000004\tsub4\tlive\t0\tproofs/mo-rejected.lean\t{}\tsorryAx\t",
                sha256_hex(proof_math_rejected.as_bytes())
            ),
            format!(
                "1700000005\tsub5\tlive\t0\tproofs/mo-updated.lean\t{}\treceipt\t105",
                sha256_hex(b"old version")
            ),
        ];
        fs::write(&tsv, rows.join("\n") + "\n").expect("write tsv");

        let mock_solved = json!({
            "solved": [
                {"problem_id": "mo-solved-root-c2", "points": 48},
                {"problem_id": "mo-partial-c2.R1.H1", "points": 0}
            ]
        });
        let solved_ids = parse_solved_ids(&mock_solved);
        assert!(solved_ids.contains("mo-solved-root-c2"));
        assert!(solved_ids.contains("mo-partial-c2.R1.H1"));

        let accepted = load_accepted_receipts(&tsv).expect("load receipts");
        assert_eq!(accepted.len(), 4);

        let candidates = vec![
            SubmitItem {
                path: "proofs/mo-solved-root-c2.lean".into(),
                data: proof_open.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-solved-root-c2.R1.H2.lean".into(),
                data: proof_open.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-partial-c2.R1.H1.lean".into(),
                data: proof_open.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-partial-c2.R1.H2.lean".into(),
                data: proof_open.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-receipted.lean".into(),
                data: proof_receipted.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-already.lean".into(),
                data: proof_already.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-queued.lean".into(),
                data: proof_queued_dup.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-rejected.lean".into(),
                data: proof_math_rejected.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-updated.lean".into(),
                data: proof_updated.into(),
                pr: 0,
            },
            SubmitItem {
                path: "proofs/mo-open-c2.lean".into(),
                data: proof_open.into(),
                pr: 0,
            },
        ];

        let open = filter_open_items(candidates, &solved_ids, &accepted);
        let open_paths: Vec<&str> = open.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            open_paths,
            vec![
                "proofs/mo-partial-c2.R1.H2.lean",
                "proofs/mo-rejected.lean",
                "proofs/mo-updated.lean",
                "proofs/mo-open-c2.lean",
            ]
        );
    }

    #[test]
    fn idempotent_resubmission_avoids_duplicate_receipt_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let item_a = sample_item("mo-idem-a", "theorem a : True := trivial\n");
        let item_b = sample_item("mo-idem-b", "theorem b : True := trivial\n");

        assert!(is_accepted_status("receipt"));
        assert!(is_accepted_status("already_received"));
        assert!(is_accepted_status("identical_to_an_earlier_receipt"));
        assert!(is_accepted_status("identical_to_a_queued_receipt"));
        assert!(!is_accepted_status("sorryAx"));

        // 1. Initial accepted receipt for item_a.
        let initial_resp = json!({
            "ok": true,
            "submission": "sub-1",
            "mode": "live",
            "receipts": [{"path": item_a.path, "seq": 500}],
            "rejected": []
        });
        let added1 =
            record_receipt_rows(dir.path(), 1700001000, std::slice::from_ref(&item_a), &initial_resp)
                .expect("record initial");
        assert_eq!(added1, 1);

        // 2. Replaying the exact same response (even at a later timestamp) adds 0 rows.
        let added2 =
            record_receipt_rows(dir.path(), 1700001005, std::slice::from_ref(&item_a), &initial_resp)
                .expect("replay identical");
        assert_eq!(added2, 0);

        // 3. Re-submitting item_a receiving `already_received` adds 0 rows.
        let dup_already = json!({
            "ok": true,
            "submission": "sub-2",
            "mode": "live",
            "receipts": [],
            "rejected": [{"path": item_a.path, "reason": "already_received", "receipt": 500}]
        });
        let added3 =
            record_receipt_rows(dir.path(), 1700001010, std::slice::from_ref(&item_a), &dup_already)
                .expect("already_received");
        assert_eq!(added3, 0);

        // 4. Re-submitting item_a receiving `identical_to_a_queued_receipt` adds 0 rows.
        let dup_queued = json!({
            "ok": true,
            "submission": "sub-3",
            "mode": "live",
            "receipts": [],
            "rejected": [{"path": item_a.path, "reason": "identical_to_a_queued_receipt", "receipt": 500}]
        });
        let added4 =
            record_receipt_rows(dir.path(), 1700001020, std::slice::from_ref(&item_a), &dup_queued)
                .expect("identical_to_a_queued_receipt");
        assert_eq!(added4, 0);

        // 5. Submitting a previously unseen item_b whose first response is `identical_to_a_queued_receipt`
        // records it ONCE so local state recognizes acceptance, and a subsequent retry adds 0 rows.
        let first_queued_b = json!({
            "ok": true,
            "submission": "sub-4",
            "mode": "live",
            "receipts": [],
            "rejected": [{"path": item_b.path, "reason": "identical_to_a_queued_receipt", "receipt": 501}]
        });
        let added5 = record_receipt_rows(
            dir.path(),
            1700001030,
            std::slice::from_ref(&item_b),
            &first_queued_b,
        )
        .expect("first queued_b");
        assert_eq!(added5, 1);

        let second_queued_b = json!({
            "ok": true,
            "submission": "sub-5",
            "mode": "live",
            "receipts": [],
            "rejected": [{"path": item_b.path, "reason": "already_received", "receipt": 501}]
        });
        let added6 = record_receipt_rows(
            dir.path(),
            1700001040,
            std::slice::from_ref(&item_b),
            &second_queued_b,
        )
        .expect("second queued_b");
        assert_eq!(added6, 0);

        let tsv_lines: Vec<String> = fs::read_to_string(dir.path().join("receipts.tsv"))
            .expect("read tsv")
            .lines()
            .map(str::to_owned)
            .collect();
        // Header + item_a + item_b = exactly 3 lines.
        assert_eq!(tsv_lines.len(), 3, "unexpected lines: {tsv_lines:?}");
    }

    #[test]
    fn retry_classification_and_exponential_backoff_with_jitter() {
        for code in [408, 429, 500, 502, 503, 504] {
            assert_eq!(classify_http_status(code), RetryDisposition::Retryable);
            assert!(is_retryable_status(code));
        }
        for code in [200, 201, 400, 401, 403, 404, 422] {
            assert_eq!(classify_http_status(code), RetryDisposition::Terminal);
            assert!(!is_retryable_status(code));
        }

        let policy = RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_secs(2),
            max_delay: Duration::from_secs(20),
        };
        // Full jitter (1.0) => exact exponential series capped at 20s: 2s, 4s, 8s, 16s, 20s.
        assert_eq!(
            backoff_delay_with_jitter(policy, 0, 1.0),
            Duration::from_secs(2)
        );
        assert_eq!(
            backoff_delay_with_jitter(policy, 1, 1.0),
            Duration::from_secs(4)
        );
        assert_eq!(
            backoff_delay_with_jitter(policy, 2, 1.0),
            Duration::from_secs(8)
        );
        assert_eq!(
            backoff_delay_with_jitter(policy, 3, 1.0),
            Duration::from_secs(16)
        );
        assert_eq!(
            backoff_delay_with_jitter(policy, 4, 1.0),
            Duration::from_secs(20)
        );
        // Zero jitter (0.0) => half exponential series: 1s, 2s, 4s, 8s, 10s.
        assert_eq!(
            backoff_delay_with_jitter(policy, 0, 0.0),
            Duration::from_secs(1)
        );
        assert_eq!(
            backoff_delay_with_jitter(policy, 4, 0.0),
            Duration::from_secs(10)
        );

        // Simulated transient 503 -> 429 -> 200 retry cycle writes exactly 1 receipt row.
        let dir = tempfile::tempdir().expect("tempdir");
        let item = sample_item("mo-retry-ok", "theorem r : True := trivial\n");
        let mut sleeps = Vec::new();
        let outcome = retry_with_backoff_using(
            policy,
            |attempt| match attempt {
                0 => AttemptOutcome::Retry(503u16),
                1 => AttemptOutcome::Retry(429u16),
                _ => AttemptOutcome::Done((
                    200u16,
                    json!({
                        "ok": true,
                        "submission": "sub-retry",
                        "mode": "live",
                        "receipts": [{"path": item.path, "seq": 777}],
                        "rejected": []
                    }),
                )),
            },
            |d| sleeps.push(d),
            |_| 0.5,
        );
        let (code, resp) = outcome.expect("should succeed on 3rd attempt");
        assert_eq!(code, 200);
        assert_eq!(
            sleeps,
            vec![Duration::from_millis(1500), Duration::from_millis(3000)]
        );
        let added = record_receipt_rows(dir.path(), 1700002000, &[item], &resp).expect("record");
        assert_eq!(added, 1);

        // Fatal 400 stops immediately with 0 retries.
        let mut fatal_sleeps = Vec::new();
        let fatal: std::result::Result<(), u16> = retry_with_backoff_using(
            policy,
            |_| AttemptOutcome::Fatal(400),
            |d| fatal_sleeps.push(d),
            |_| 0.5,
        );
        assert_eq!(fatal, Err(400));
        assert!(fatal_sleeps.is_empty());

        // Persistent 503 exhausts max_attempts.
        let mut attempts = 0usize;
        let exhausted: std::result::Result<(), u16> = retry_with_backoff_using(
            RetryPolicy {
                max_attempts: 3,
                base_delay: Duration::from_secs(1),
                max_delay: Duration::from_secs(10),
            },
            |_| {
                attempts += 1;
                AttemptOutcome::Retry(503)
            },
            |_| {},
            |_| 0.5,
        );
        assert_eq!(exhausted, Err(503));
        assert_eq!(attempts, 3);
    }

    #[test]
    fn dead_letter_quarantine_separates_math_rejections_from_transient_infra() {
        assert_eq!(
            classify_failure("declaration uses 'sorry' (sorryAx)", Some(200)),
            FailureKind::MathematicalRejection
        );
        assert_eq!(
            classify_failure("application type mismatch at term h", Some(200)),
            FailureKind::MathematicalRejection
        );
        assert_eq!(
            classify_failure("unsolved goals remaining", None),
            FailureKind::MathematicalRejection
        );
        assert_eq!(
            classify_failure("upstream 503 Service Unavailable", Some(503)),
            FailureKind::TransientInfra
        );
        assert_eq!(
            classify_failure("rate limit exceeded", Some(429)),
            FailureKind::TransientInfra
        );
        assert_eq!(
            classify_failure("connection timed out while sending request", None),
            FailureKind::TransientInfra
        );
        assert_eq!(
            classify_failure("invalid signature format", Some(400)),
            FailureKind::TerminalOther
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let qroot = dir.path().join("quarantine");
        let active_ticket = dir.path().join("ticket_1.json");
        fs::write(&active_ticket, b"{}").expect("write ticket");

        let math_proof = b"theorem bad : False := by sorry\n";
        let rec_math = quarantine_entry(
            &qroot,
            "proofs/mo-math-bad.lean",
            math_proof,
            "forbidden axiom sorryAx detected",
            Some(200),
            Some(&active_ticket),
        )
        .expect("quarantine math rejection");
        assert_eq!(rec_math.kind, FailureKind::MathematicalRejection);
        assert!(rec_math.entry_path.starts_with(qroot.join("math_rejected")));
        assert!(!active_ticket.exists(), "active ticket must be removed after quarantine");
        let math_json: Value =
            serde_json::from_slice(&fs::read(&rec_math.entry_path).expect("read math json"))
                .expect("parse math json");
        assert_eq!(math_json["failure_kind"], "math_rejected");
        assert_eq!(math_json["retryable"], false);
        assert_eq!(math_json["sha256"], sha256_hex(math_proof));

        let infra_proof = b"theorem good : True := trivial\n";
        let rec_infra = quarantine_entry(
            &qroot,
            "proofs/mo-infra-503.lean",
            infra_proof,
            "HTTP 503 service unavailable",
            Some(503),
            None,
        )
        .expect("quarantine transient infra");
        assert_eq!(rec_infra.kind, FailureKind::TransientInfra);
        assert!(rec_infra
            .entry_path
            .starts_with(qroot.join("transient_infra")));
        let infra_json: Value =
            serde_json::from_slice(&fs::read(&rec_infra.entry_path).expect("read infra json"))
                .expect("parse infra json");
        assert_eq!(infra_json["failure_kind"], "transient_infra");
        assert_eq!(infra_json["retryable"], true);
        let saved_proof = fs::read(
            infra_json["proof_file"]
                .as_str()
                .expect("proof_file string"),
        )
        .expect("read saved proof");
        assert_eq!(saved_proof, infra_proof);

        // Invalid path fails closed without writing.
        assert!(quarantine_entry(
            &qroot,
            "../etc/passwd",
            b"bad",
            "sorryAx",
            Some(200),
            None
        )
        .is_err());
    }

    #[test]
    fn toolchain_pins_load_repo_file_and_validate_errors() {
        // Load the real repository configs/lean-toolchain.pins file.
        let repo_pins = load_toolchain_pins().expect("load repo configs/lean-toolchain.pins");
        assert_eq!(repo_pins.lean_toolchain, "leanprover/lean4:v4.33.1");
        assert_eq!(
            repo_pins.mathlib_rev,
            "0df444a360eaa60ab8c11dca51a86af692955474"
        );
        assert_eq!(
            repo_pins.formal_conjectures_rev,
            "9097e2f90e66d2f6244209cb1c07f7120d17ec53"
        );
        assert_eq!(repo_pins.max_submit_batch, MAX_SUBMIT_BATCH);

        // Synthetic valid pins without MAX_SUBMIT_BATCH defaults to MAX_SUBMIT_BATCH.
        let parsed = parse_toolchain_pins(
            "# comment\n\nLEAN_TOOLCHAIN=\"leanprover/lean4:v4.33.1\"\nMATHLIB_REV=abcdef0123456789\nFORMAL_CONJECTURES_REV=0123456789abcdef\n",
        )
        .expect("valid synthetic pins");
        assert_eq!(parsed.max_submit_batch, MAX_SUBMIT_BATCH);

        // Error cases.
        assert!(parse_toolchain_pins("LEAN_TOOLCHAIN=v4\nMATHLIB_REV=abcdef0\n").is_err());
        assert!(parse_toolchain_pins(
            "LEAN_TOOLCHAIN=v4\nMATHLIB_REV=not-hex!\nFORMAL_CONJECTURES_REV=abcdef0\n"
        )
        .is_err());
        assert!(parse_toolchain_pins(
            "LEAN_TOOLCHAIN=v4\nMATHLIB_REV=abcdef0\nFORMAL_CONJECTURES_REV=abcdef0\nMAX_SUBMIT_BATCH=201\n"
        )
        .is_err());
        assert!(parse_toolchain_pins(
            "LEAN_TOOLCHAIN=v4\nMATHLIB_REV=abcdef0\nFORMAL_CONJECTURES_REV=abcdef0\nMAX_SUBMIT_BATCH=0\n"
        )
        .is_err());
        assert!(parse_toolchain_pins("MALFORMED_LINE_NO_EQUALS\n").is_err());
    }

    #[test]
    fn valid_repo_path_and_problem_id_helpers() {
        assert!(valid_repo_path("proofs/mo-12345-c2.lean"));
        assert!(valid_repo_path("reductions/mo-12345-c2.R1.lean"));
        assert!(valid_repo_path("statements/oeis_a000001.lean"));
        assert!(!valid_repo_path("proofs/../secret.lean"));
        assert!(!valid_repo_path("proofs/sub/a.lean"));
        assert!(!valid_repo_path("other/mo-1.lean"));
        assert!(!valid_repo_path("proofs/.lean"));

        assert_eq!(
            extract_problem_id("proofs/mo-123-c2.R1.H2.lean").expect("extract"),
            "mo-123-c2.R1.H2"
        );
        assert_eq!(root_problem_id("mo-123-c2.R1.H2"), "mo-123-c2");
        assert_eq!(root_problem_id("mo-123-c2"), "mo-123-c2");
    }

    #[test]
    fn crash_recovery_leftover_tmp_files_do_not_corrupt_receipt_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let item_a = sample_item("mo-tmp-a", "theorem tmp_a : True := trivial\n");
        let item_b = sample_item("mo-tmp-b", "theorem tmp_b : True := trivial\n");

        // Write initial valid receipt row.
        let resp_a = json!({
            "ok": true,
            "submission": "sub-tmp-1",
            "mode": "live",
            "receipts": [{"path": item_a.path, "seq": 901}],
            "rejected": []
        });
        let added_a = record_receipt_rows(
            dir.path(),
            1700003000,
            std::slice::from_ref(&item_a),
            &resp_a,
        )
        .expect("record initial receipt");
        assert_eq!(added_a, 1);

        // Simulate a mid-write crash leaving stale .tmp files next to receipts.tsv and ledger files.
        fs::write(
            dir.path().join("receipts.tsv.tmp"),
            b"CORRUPT\tPARTIAL\tTMP\tROW",
        )
        .expect("write receipts.tsv.tmp");
        fs::write(
            dir.path().join(".tmpcrash1234"),
            b"\x00\xffhalf-written tempfile",
        )
        .expect("write .tmpcrash1234");
        fs::write(
            dir.path().join("raw_responses.jsonl.tmp"),
            b"{\"ts\":1700003001,\"truncated\":",
        )
        .expect("write raw_responses.jsonl.tmp");
        let tx_dir = dir.path().join("transactions");
        fs::create_dir_all(&tx_dir).expect("mkdir transactions");
        fs::write(tx_dir.join("1700003001_deadbeef.json.tmp"), b"{truncated")
            .expect("write tx tmp");

        // Subsequent receipt write must succeed cleanly without corruption.
        let resp_b = json!({
            "ok": true,
            "submission": "sub-tmp-2",
            "mode": "live",
            "receipts": [{"path": item_b.path, "seq": 902}],
            "rejected": []
        });
        let added_b = record_receipt_rows(
            dir.path(),
            1700003010,
            std::slice::from_ref(&item_b),
            &resp_b,
        )
        .expect("record receipt after stale tmp files");
        assert_eq!(added_b, 1);

        let tsv_path = dir.path().join("receipts.tsv");
        let accepted = load_accepted_receipts(&tsv_path).expect("load accepted receipts");
        assert_eq!(accepted.len(), 2);
        assert!(accepted.contains(&(item_a.path.clone(), sha256_hex(item_a.data.as_bytes()))));
        assert!(accepted.contains(&(item_b.path.clone(), sha256_hex(item_b.data.as_bytes()))));

        let lines: Vec<String> = fs::read_to_string(&tsv_path)
            .expect("read receipts.tsv")
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 3, "expected header + 2 valid rows: {lines:?}");
        assert_eq!(lines[0], RECEIPTS_HEADER);
    }

    #[test]
    fn crash_recovery_truncated_trailing_row_preserves_prior_rows_and_recovers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tsv_path = dir.path().join("receipts.tsv");
        let item_prior = sample_item("mo-prior-ok", "theorem prior : True := trivial\n");
        let item_after = sample_item("mo-after-trunc", "theorem after : True := trivial\n");
        let prior_sha = sha256_hex(item_prior.data.as_bytes());

        // Seed receipts.tsv with a valid header, a valid prior row, and a truncated
        // partial trailing row WITHOUT a terminating newline (including trailing invalid UTF-8).
        let mut raw = format!(
            "{RECEIPTS_HEADER}\n1700004000\tsub-prior\tlive\t0\t{}\t{prior_sha}\treceipt\t1001\n1700004001\tsub-crash\tlive\t0\tproofs/mo-partial",
            item_prior.path
        )
        .into_bytes();
        raw.extend_from_slice(&[0xff, 0xfe]);
        fs::write(&tsv_path, &raw).expect("write truncated receipts.tsv");

        // Loading must not panic and must retain the valid prior row while ignoring the partial row.
        let accepted_before = load_accepted_receipts(&tsv_path).expect("load with truncated tail");
        assert_eq!(accepted_before.len(), 1);
        assert!(accepted_before.contains(&(item_prior.path.clone(), prior_sha.clone())));

        // Replaying the prior item must still deduplicate (0 rows added).
        let replay_prior = json!({
            "ok": true,
            "submission": "sub-prior-dup",
            "mode": "live",
            "receipts": [],
            "rejected": [{"path": item_prior.path, "reason": "already_received", "receipt": 1001}]
        });
        let added_dup = record_receipt_rows(
            dir.path(),
            1700004005,
            std::slice::from_ref(&item_prior),
            &replay_prior,
        )
        .expect("dedup prior row despite truncated tail");
        assert_eq!(added_dup, 0);

        // Appending a new valid receipt row must terminate the partial row safely and write
        // the new row on its own clean line without corrupting either row.
        let resp_after = json!({
            "ok": true,
            "submission": "sub-after",
            "mode": "live",
            "receipts": [{"path": item_after.path, "seq": 1002}],
            "rejected": []
        });
        let added_after = record_receipt_rows(
            dir.path(),
            1700004010,
            std::slice::from_ref(&item_after),
            &resp_after,
        )
        .expect("append new receipt after truncated tail");
        assert_eq!(added_after, 1);

        let accepted_after = load_accepted_receipts(&tsv_path).expect("load after recovery");
        assert_eq!(accepted_after.len(), 2);
        assert!(accepted_after.contains(&(item_prior.path.clone(), prior_sha)));
        assert!(accepted_after.contains(&(
            item_after.path.clone(),
            sha256_hex(item_after.data.as_bytes())
        )));
    }

    #[test]
    fn crash_recovery_exclusive_lock_contention_returns_clean_error_without_corrupting_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let item_a = sample_item("mo-lock-a", "theorem lock_a : True := trivial\n");
        let item_b = sample_item("mo-lock-b", "theorem lock_b : True := trivial\n");

        // Record an initial valid row so we can verify it stays byte-for-byte intact under contention.
        let resp_a = json!({
            "ok": true,
            "submission": "sub-lock-1",
            "mode": "live",
            "receipts": [{"path": item_a.path, "seq": 2001}],
            "rejected": []
        });
        let added_a = record_receipt_rows(
            dir.path(),
            1700005000,
            std::slice::from_ref(&item_a),
            &resp_a,
        )
        .expect("record initial row");
        assert_eq!(added_a, 1);

        let tsv_path = dir.path().join("receipts.tsv");
        let snapshot_before = fs::read(&tsv_path).expect("snapshot tsv before contention");

        // Hold an exclusive lock on the ledger lock file from an independent handle.
        let held_lock = try_lock_ledger(dir.path()).expect("acquire initial exclusive ledger lock");

        // Direct lock acquisition must fail cleanly with a contention error.
        let lock_err = try_lock_ledger(dir.path()).unwrap_err();
        assert!(
            lock_err.to_string().contains("ledger lock contended"),
            "expected contention error, got: {lock_err:#}"
        );

        // Attempt to record rows while locked must return Err cleanly (no panic, no block, no mutation).
        let resp_b = json!({
            "ok": true,
            "submission": "sub-lock-2",
            "mode": "live",
            "receipts": [{"path": item_b.path, "seq": 2002}],
            "rejected": []
        });
        let write_err = record_receipt_rows(
            dir.path(),
            1700005010,
            std::slice::from_ref(&item_b),
            &resp_b,
        )
        .unwrap_err();
        assert!(
            write_err.to_string().contains("ledger lock contended"),
            "expected contention error on record_receipt_rows, got: {write_err:#}"
        );

        // Verify receipts.tsv was not corrupted or partially written.
        let snapshot_during = fs::read(&tsv_path).expect("snapshot tsv during contention");
        assert_eq!(snapshot_before, snapshot_during);

        // Releasing the exclusive lock allows subsequent writes to proceed cleanly.
        drop(held_lock);
        let added_b = record_receipt_rows(
            dir.path(),
            1700005020,
            std::slice::from_ref(&item_b),
            &resp_b,
        )
        .expect("record row after lock release");
        assert_eq!(added_b, 1);

        let accepted = load_accepted_receipts(&tsv_path).expect("load accepted receipts");
        assert_eq!(accepted.len(), 2);
        assert!(accepted.contains(&(item_a.path.clone(), sha256_hex(item_a.data.as_bytes()))));
        assert!(accepted.contains(&(item_b.path.clone(), sha256_hex(item_b.data.as_bytes()))));
    }

    #[test]
    fn offline_fixture_sample_proof_passes_pre_submission_checks() {
        let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("receipts-rs parent dir")
            .join("tests/fixtures/sample_proof.lean");
        assert!(
            fixture_path.is_file(),
            "offline fixture missing: {}",
            fixture_path.display()
        );

        let repo_path = "proofs/sample_proof.lean";
        let item = one(
            repo_path,
            fixture_path.to_str().expect("utf-8 fixture path"),
        )
        .expect("load offline fixture via one()");

        // Pre-submission content & path checks pass cleanly.
        pre_submission_check(&item.path, &item.data)
            .expect("sample_proof.lean must pass pre_submission_check");
        validate_batch_size(1).expect("batch size 1 valid");

        // Manifest generation succeeds and includes the fixture digest.
        let (manifest, files) = build_submission_manifest(
            std::slice::from_ref(&item),
            "offline-fixture-test",
            "2027-01-01T00:00:00Z",
            "0123456789abcdef0123456789abcdef",
        )
        .expect("build manifest for offline fixture");
        assert_eq!(files.len(), 1);
        let expected_sha = sha256_hex(item.data.as_bytes());
        assert!(manifest.contains(&format!("file {repo_path} ")));
        assert!(manifest.contains(&expected_sha));

        // Open-item filtering retains the unreceipted fixture proof.
        let open = filter_open_items(vec![item], &HashSet::new(), &HashSet::new());
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].path, repo_path);

        // Negative pre-submission checks fail closed.
        assert!(pre_submission_check(
            "proofs/bad_sorry.lean",
            "import Mathlib\ntheorem bad : False := by\n  sorry\n"
        )
        .is_err());
        assert!(pre_submission_check(
            "proofs/bad_axiom.lean",
            "import Mathlib\naxiom cheat : False\ntheorem bad : False := cheat\n"
        )
        .is_err());
        assert!(pre_submission_check(
            "statements/sample_proof.lean",
            "import Mathlib\ntheorem ok (a b : Nat) : a + b = b + a := Nat.add_comm a b\n"
        )
        .is_err());
        assert!(pre_submission_check("proofs/short.lean", "theorem t := rfl").is_err());
    }
}
