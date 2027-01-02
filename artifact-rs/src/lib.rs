#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod schema;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
    env, fs,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};

pub use schema::{
    read_csv_audit, read_json_audit, read_markdown_audit, read_markdown_audits, read_tsv_audit,
    read_tsv_audit_compat, render_delimited_audit, render_markdown_audit, table_from_json,
    table_to_json, validate_audit_table, validate_csv_round_trip, validate_json_round_trip,
    validate_markdown_round_trip, validate_schema_version, validate_tsv_round_trip,
    write_csv_audit, write_json_audit, write_markdown_audit, write_tsv_audit, AuditReportKind,
    AuditTable, AUDIT_SCHEMA_VERSION, SUPPORTED_SCHEMA_VERSIONS,
};

const CHUNK: usize = 262_144;

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").into()
}

fn cached_regex(
    cell: &'static OnceLock<std::result::Result<Regex, String>>,
    pattern: &str,
) -> Result<&'static Regex> {
    match cell.get_or_init(|| Regex::new(pattern).map_err(|err| err.to_string())) {
        Ok(re) => Ok(re),
        Err(err) => bail!("failed to compile regex {pattern:?}: {err}"),
    }
}

/// Compute lowercase hex SHA-256 digest for in-memory bytes.
pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Compute lowercase hex SHA-256 digest for a local file.
pub fn sha256_file(path: &Path) -> Result<String> {
    let data = fs::read(path)
        .with_context(|| format!("failed to read file {} for SHA-256", path.display()))?;
    Ok(sha256_hex(&data))
}

/// Compare two byte slices by SHA-256 digest.
pub fn compare_sha256_bytes(a: &[u8], b: &[u8]) -> bool {
    Sha256::digest(a) == Sha256::digest(b)
}

/// Compare two local files by SHA-256 digest.
pub fn compare_sha256_files(a: &Path, b: &Path) -> Result<bool> {
    Ok(sha256_file(a)? == sha256_file(b)?)
}

/// Verify that a local file's SHA-256 digest matches `expected_hex` (case-insensitive 64-hex string).
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<()> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("expected 64-character hex SHA-256 digest, got {expected_hex:?}");
    }
    let actual = sha256_file(path)?;
    if actual != expected {
        bail!(
            "SHA-256 mismatch for {}: expected {expected}, got {actual}",
            path.display()
        );
    }
    Ok(())
}

/// Compute the standard Git blob SHA-1 OID (`blob <len>\0<data>`).
pub fn git_blob_oid(data: &[u8]) -> String {
    let mut hash = sha1::Sha1::new();
    hash.update(format!("blob {}\0", data.len()));
    hash.update(data);
    hash.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Compute an offline IPFS CIDv1 raw-leaf SHA-256 identifier (files > 262,144 bytes delegate to offline `ipfs`).
pub fn compute_cidv1(data: &[u8]) -> Result<String> {
    if data.len() > CHUNK {
        let mut input = tempfile::tempfile()?;
        input.write_all(data)?;
        input.seek(SeekFrom::Start(0))?;
        let result = Command::new(env::var("LTS_IPFS_BIN").unwrap_or_else(|_| "ipfs".into()))
            .args([
                "--offline",
                "add",
                "--only-hash",
                "--cid-version=1",
                "--raw-leaves",
                "-Q",
            ])
            .stdin(Stdio::from(input))
            .output()
            .context(
                "large artifact requires locally installed IPFS and an initialized IPFS_PATH",
            )?;
        if !result.status.success() {
            bail!(
                "offline IPFS failed: {}",
                String::from_utf8_lossy(&result.stderr)
            )
        }
        return Ok(String::from_utf8(result.stdout)?.trim().into());
    }
    let mut raw = vec![1, 0x55, 0x12, 0x20];
    raw.extend_from_slice(&Sha256::digest(data));
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    let (mut acc, mut bits) = (0u32, 0usize);
    let mut out = String::from("b");
    for byte in raw {
        acc = (acc << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(alphabet[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(alphabet[((acc << (5 - bits)) & 31) as usize] as char);
    }
    Ok(out)
}

/// Heuristic Lean normalization: strip nested block comments (`/- ... -/`) and line comments
/// (`-- ...`) outside quoted strings, then collapse whitespace.
pub fn normalize_lean_source(text: &str) -> Vec<u8> {
    let c: Vec<char> = text.chars().collect();
    let (mut i, mut depth, mut in_string) = (0, 0usize, false);
    let mut out = String::new();
    while i < c.len() {
        let a = c[i];
        let b = c.get(i + 1).copied();
        if depth > 0 {
            if a == '/' && b == Some('-') {
                depth += 1;
                i += 2;
            } else if a == '-' && b == Some('/') {
                depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            out.push(a);
            if a == '\\' {
                if let Some(escaped) = b {
                    out.push(escaped);
                    i += 2;
                    continue;
                }
            }
            if a == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if a == '"' {
            in_string = true;
            out.push(a);
            i += 1;
        } else if a == '/' && b == Some('-') {
            depth = 1;
            i += 2;
        } else if a == '-' && b == Some('-') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            out.push(' ');
        } else {
            out.push(a);
            i += 1;
        }
    }
    out.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .into_bytes()
}

/// Extract a Lean problem identifier from a PR title, skipping empty and `[batch]` titles.
pub fn extract_problem_id(title: &str) -> Result<Option<String>> {
    static TITLE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    static ID: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();

    let t = title.trim();
    if t.is_empty() || t.to_lowercase().contains("[batch]") {
        return Ok(None);
    }
    let title_re = cached_regex(
        &TITLE,
        r"(?i)^(?:statement|proof|reduction)\s*:\s*([A-Za-z0-9_.'-]+)",
    )?;
    let Some(candidate) = title_re
        .captures(t)
        .and_then(|c| c.get(1).map(|m| m.as_str().to_owned()))
        .or_else(|| {
            t.split(':')
                .next()?
                .split_whitespace()
                .next()
                .map(str::to_owned)
        })
    else {
        return Ok(None);
    };

    let id_re = cached_regex(&ID, r"^[A-Za-z0-9_.'-]+$")?;
    if id_re.is_match(&candidate) {
        Ok(Some(candidate))
    } else {
        Ok(None)
    }
}

/// Infer the expected repository path (`statements/`, `reductions/`, or `proofs/`) for a problem ID.
pub fn guess_artifact_path(title: &str, id: &str) -> Result<String> {
    static RED: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    let red_re = cached_regex(&RED, r"\.R\d+$")?;
    let dir = if title.trim().to_lowercase().starts_with("statement:") {
        "statements"
    } else if red_re.is_match(id) {
        "reductions"
    } else {
        "proofs"
    };
    Ok(format!("{dir}/{id}.lean"))
}

/// Loaded local artifact record with raw/normalized bytes, SHA-256 digest, and CIDv1 identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub n: u64,
    pub author: String,
    pub created: String,
    pub state: String,
    pub pid: String,
    pub path: String,
    pub source: String,
    pub data: Vec<u8>,
    pub norm: Vec<u8>,
    pub sha256: String,
    pub cid: String,
    pub ncid: String,
}

/// CLI configuration for the offline audit commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub input: PathBuf,
    pub out: PathBuf,
    pub exports: PathBuf,
    pub author: String,
}

/// Parse CLI arguments for the audit binaries.
pub fn parse_config(args: &[String]) -> Result<Config> {
    let mut input = None;
    let mut out = PathBuf::from("artifact-report");
    let mut exports = PathBuf::from("pr_exports");
    let mut author = "faddat".to_string();
    let mut i = 0;
    while i < args.len() {
        let value = args
            .get(i + 1)
            .with_context(|| format!("option {} requires a value", args[i]))?;
        match args[i].as_str() {
            "--input" => input = Some(PathBuf::from(value)),
            "--out" => out = PathBuf::from(value),
            "--exports" => exports = PathBuf::from(value),
            "--author" => author = value.clone(),
            other => bail!("unknown option {other}"),
        }
        i += 2;
    }
    Ok(Config {
        input: input.context("--input <local metadata.json|jsonl|tsv> is required")?,
        out,
        exports,
        author,
    })
}

fn load_metadata(path: &Path) -> Result<Vec<Value>> {
    let data = fs::read_to_string(path)
        .with_context(|| format!("missing or unreadable metadata file {}", path.display()))?;
    if data.trim_start().starts_with('[') {
        Ok(serde_json::from_str::<Value>(&data)
            .with_context(|| format!("failed to parse JSON array metadata {}", path.display()))?
            .as_array()
            .context("expected top-level JSON array in metadata file")?
            .clone())
    } else {
        data.lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(idx, line)| {
                serde_json::from_str(line).with_context(|| {
                    format!(
                        "failed to parse JSONL line {} in {}",
                        idx + 1,
                        path.display()
                    )
                })
            })
            .collect()
    }
}

/// Load and deduplicate local artifacts referenced by `c.input`.
pub fn load_artifacts(c: &Config) -> Result<Vec<Artifact>> {
    let valid_path = Regex::new(r"^(proofs|reductions|statements)/[A-Za-z0-9_.'-]+\.lean$")?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for v in load_metadata(&c.input)? {
        let n = v["number"]
            .as_u64()
            .or_else(|| v["n"].as_u64())
            .context("metadata requires number or n")?;
        let title = if v["title"].is_string() {
            s(&v, "title")
        } else {
            s(&v, "t")
        };
        let explicit = s(&v, "path");
        let paths: Vec<String> = if !explicit.is_empty() {
            vec![explicit]
        } else if let Some(paths) = v["paths"].as_array() {
            paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        } else {
            let Some(id) = extract_problem_id(&title)? else {
                continue;
            };
            vec![guess_artifact_path(&title, &id)?]
        };
        let author = if let Some(a) = v["author"].as_str() {
            a.to_string()
        } else if v["author"]["login"].is_string() {
            s(&v["author"], "login")
        } else {
            s(&v, "a")
        };
        if author.is_empty() {
            bail!("PR {n}: missing author; attribution cannot be inferred");
        }
        let created = if v["createdAt"].is_string() {
            s(&v, "createdAt")
        } else {
            s(&v, "c")
        };
        let state = if v["state"].is_string() {
            s(&v, "state")
        } else {
            s(&v, "s")
        };
        for path in paths {
            if !valid_path.is_match(&path) {
                bail!("invalid path {path}");
            }
            if !seen.insert((n, path.clone())) {
                continue;
            }
            let local = if let Some(f) = v["local_file"].as_str() {
                let p = PathBuf::from(f);
                if p.is_absolute() {
                    p
                } else {
                    c.input.parent().unwrap_or(Path::new(".")).join(p)
                }
            } else {
                c.exports.join(n.to_string()).join(&path)
            };
            let data = fs::read(&local).with_context(|| {
                format!("missing local artifact {} for PR {n}", local.display())
            })?;
            let norm = normalize_lean_source(&String::from_utf8_lossy(&data));
            let file_name = path
                .rsplit('/')
                .next()
                .context("artifact path has no filename component")?;
            let id = file_name.trim_end_matches(".lean").to_owned();
            let digest = sha256_hex(&data);
            out.push(Artifact {
                n,
                author: author.clone(),
                created: created.clone(),
                state: state.clone(),
                pid: id,
                path,
                source: s(&v, "source"),
                cid: compute_cidv1(&data)?,
                ncid: compute_cidv1(&norm)?,
                sha256: digest,
                data,
                norm,
            });
        }
    }
    Ok(out)
}

/// Run the local IPFS CID match audit (`run_ipfs_cid_audit`) and emit schema-versioned
/// TSV, Markdown, and JSON reports.
pub fn run_ipfs_cid_audit(c: &Config, art: &[Artifact]) -> Result<()> {
    let ours: Vec<_> = art.iter().filter(|a| a.author == c.author).collect();
    let others: Vec<_> = art.iter().filter(|a| a.author != c.author).collect();

    for (name, title, group) in [
        ("faddat_cids.tsv", "Reference author CIDs", &ours),
        ("others_cids.tsv", "Other authors CIDs", &others),
    ] {
        let rows: Vec<Vec<String>> = group
            .iter()
            .map(|a| {
                vec![
                    a.source.clone(),
                    format!("PR#{}", a.n),
                    a.path.clone(),
                    a.cid.clone(),
                    a.ncid.clone(),
                    a.data.len().to_string(),
                    a.norm.len().to_string(),
                ]
            })
            .collect();
        let table = AuditTable::new(AuditReportKind::AuthorCids, title, rows)?;
        write_tsv_audit(&c.out.join(name), &table)?;
    }

    let mut exact: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    let mut norm: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    for a in others {
        exact.entry(&a.cid).or_default().push(a);
        norm.entry(&a.ncid).or_default().push(a);
    }

    let mut rows = Vec::new();
    for a in ours {
        let exacts: Vec<_> = exact
            .get(a.cid.as_str())
            .into_iter()
            .flatten()
            .filter(|b| a.data == b.data)
            .collect();
        let (kind, matches) = if !exacts.is_empty() {
            ("EXACT", exacts)
        } else {
            (
                "NORMALIZED",
                norm.get(a.ncid.as_str())
                    .into_iter()
                    .flatten()
                    .filter(|b| a.norm == b.norm)
                    .collect(),
            )
        };
        for b in matches {
            rows.push(vec![
                kind.into(),
                a.source.clone(),
                format!("PR#{}", a.n),
                a.path.clone(),
                b.source.clone(),
                b.path.clone(),
                a.cid.clone(),
                a.ncid.clone(),
                a.data.len().to_string(),
                a.norm.len().to_string(),
            ]);
        }
    }

    let table = AuditTable::new(
        AuditReportKind::MatchingCids,
        "Local IPFS CID match audit",
        rows,
    )?;
    write_tsv_audit(&c.out.join("matching_cids.tsv"), &table)?;
    write_markdown_audit(&c.out.join("matching_cids_report.md"), &table)?;
    write_json_audit(&c.out.join("matching_cids.json"), &table)?;
    Ok(())
}

/// Run the cross-PR earlier-author match audit (`audit_cross_pr_cids`) and emit schema-versioned
/// TSV, Markdown, and JSON reports.
pub fn run_cross_pr_audit(c: &Config, art: &[Artifact]) -> Result<()> {
    let mut by_pid: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    for a in art {
        if a.created.is_empty() {
            bail!("PR {} missing createdAt", a.n);
        }
        by_pid.entry(&a.pid).or_default().push(a);
    }

    let mut rows = Vec::new();
    for group in by_pid.values() {
        for a in group.iter().filter(|a| a.author == c.author) {
            for b in group
                .iter()
                .filter(|b| b.author != c.author && b.created < a.created)
            {
                let kind = if a.data == b.data {
                    "EXACT"
                } else if a.norm == b.norm {
                    "NORMALIZED"
                } else {
                    continue;
                };
                rows.push(vec![
                    kind.into(),
                    a.pid.clone(),
                    a.path.clone(),
                    a.n.to_string(),
                    a.state.clone(),
                    a.created.clone(),
                    b.author.clone(),
                    b.n.to_string(),
                    b.state.clone(),
                    b.created.clone(),
                    a.cid.clone(),
                    a.ncid.clone(),
                    a.data.len().to_string(),
                    a.norm.len().to_string(),
                ]);
            }
        }
    }

    let table = AuditTable::new(
        AuditReportKind::CrossPrMatchingCids,
        "Earlier cross-author local artifact matches",
        rows,
    )?;
    write_tsv_audit(&c.out.join("cross_pr_matching_cids.tsv"), &table)?;
    write_markdown_audit(&c.out.join("cross_pr_matching_cids.md"), &table)?;
    write_json_audit(&c.out.join("cross_pr_matching_cids.json"), &table)?;
    Ok(())
}

struct RepoMatchRow {
    bytes: usize,
    second_author: String,
    second_author_lower: String,
    second_state: String,
    second_created: String,
    fields: Vec<String>,
}

/// Run the repository-wide exact CID duplicate audit (`repo_wide_exact_cid_audit`) and emit
/// schema-versioned TSV, Markdown (summary + detail), and JSON reports.
pub fn run_repo_wide_exact_audit(c: &Config, art: &[Artifact]) -> Result<()> {
    let mut groups: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    for a in art {
        if a.created.is_empty() {
            bail!("PR {} missing createdAt", a.n);
        }
        groups.entry(&a.cid).or_default().push(a);
    }

    let mut matched = Vec::new();
    for group in groups.values_mut() {
        group.sort_by(|a, b| (&a.created, a.n).cmp(&(&b.created, b.n)));
        let Some((first, later_entries)) = group.split_first() else {
            continue;
        };
        for later in later_entries {
            if later.author == first.author
                || later.created <= first.created
                || later.data != first.data
            {
                continue;
            }
            let bytes = later.data.len();
            matched.push(RepoMatchRow {
                bytes,
                second_author: later.author.clone(),
                second_author_lower: later.author.to_lowercase(),
                second_state: later.state.clone(),
                second_created: later.created.clone(),
                fields: vec![
                    later.cid.clone(),
                    bytes.to_string(),
                    later.path.clone(),
                    first.author.clone(),
                    first.n.to_string(),
                    first.state.clone(),
                    first.created.clone(),
                    later.author.clone(),
                    later.n.to_string(),
                    later.state.clone(),
                    later.created.clone(),
                    git_blob_oid(&later.data),
                ],
            });
        }
    }

    matched.sort_by(|a, b| {
        a.second_author_lower
            .cmp(&b.second_author_lower)
            .then_with(|| b.bytes.cmp(&a.bytes))
            .then_with(|| a.second_created.cmp(&b.second_created))
    });

    let mut summary_map: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new();
    for row in &matched {
        let entry = summary_map.entry(row.second_author.clone()).or_default();
        entry.0 += usize::from(row.bytes >= 1000);
        entry.1 += 1;
        entry.2 = entry.2.max(row.bytes);
        entry.3 += usize::from(row.bytes >= 1000 && row.second_state == "MERGED");
    }

    let mut summary: Vec<_> = summary_map.into_iter().collect();
    summary.sort_by(|a, b| {
        b.1 .0
            .cmp(&a.1 .0)
            .then_with(|| b.1 .1.cmp(&a.1 .1))
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });

    let summary_rows: Vec<Vec<String>> = summary
        .into_iter()
        .map(|(author, stats)| {
            vec![
                author,
                stats.0.to_string(),
                stats.1.to_string(),
                stats.2.to_string(),
                stats.3.to_string(),
            ]
        })
        .collect();
    let detail_rows: Vec<Vec<String>> = matched.into_iter().map(|m| m.fields).collect();

    let detail_table = AuditTable::new(
        AuditReportKind::RepoWideExactMatches,
        "Detailed exact matches",
        detail_rows,
    )?;
    let summary_table = AuditTable::new(
        AuditReportKind::RepoWideSummary,
        "Local snapshot exact artifact matches",
        summary_rows,
    )?;

    write_tsv_audit(&c.out.join("all_exact_matching_cids.tsv"), &detail_table)?;
    write_json_audit(&c.out.join("all_exact_matching_cids.json"), &detail_table)?;

    let mut combined_md = render_markdown_audit(&summary_table)?;
    combined_md.push('\n');
    combined_md.push_str(&render_markdown_audit(&detail_table)?);
    let report_path = c.out.join("all_exact_matching_cids_by_second_submitter.md");
    fs::write(&report_path, combined_md)
        .with_context(|| format!("failed to write Markdown report {}", report_path.display()))?;
    Ok(())
}

struct ExactRow {
    bytes: usize,
    created: String,
    pr: u64,
    fields: Vec<String>,
}

/// Filter `EXACT` rows from a `cross_pr_matching_cids.tsv` input and render sorted
/// Markdown and JSON reports (`make_exact_md`).
pub fn run_make_exact_md(c: &Config) -> Result<()> {
    let source_table = read_tsv_audit_compat(&c.input)?;
    let index = |name: &str| {
        source_table
            .columns
            .iter()
            .position(|col| col == name)
            .with_context(|| format!("missing column {name}"))
    };
    let typ = index("match_type")?;
    let size = index("bytes")?;
    let created = index("other_created")?;
    let pr = index("other_pr")?;

    let mut exact_rows = Vec::new();
    for (row_idx, row) in source_table.rows.into_iter().enumerate() {
        if row.get(typ).map(String::as_str) != Some("EXACT") {
            continue;
        }
        let bytes = row
            .get(size)
            .with_context(|| format!("row {row_idx} missing bytes column"))?
            .parse::<usize>()
            .with_context(|| format!("row {row_idx} has invalid bytes integer"))?;
        let pr_num = row
            .get(pr)
            .with_context(|| format!("row {row_idx} missing other_pr column"))?
            .parse::<u64>()
            .with_context(|| format!("row {row_idx} has invalid other_pr integer"))?;
        let other_created = row
            .get(created)
            .with_context(|| format!("row {row_idx} missing other_created column"))?
            .clone();
        exact_rows.push(ExactRow {
            bytes,
            created: other_created,
            pr: pr_num,
            fields: row,
        });
    }

    exact_rows.sort_by(|a, b| {
        Reverse(a.bytes)
            .cmp(&Reverse(b.bytes))
            .then_with(|| a.created.cmp(&b.created))
            .then_with(|| a.pr.cmp(&b.pr))
    });

    let rows: Vec<Vec<String>> = exact_rows.into_iter().map(|r| r.fields).collect();
    let out_table = AuditTable::custom(
        AuditReportKind::ExactMatchingMarkdown.as_str(),
        "Exact matching local artifact identifiers",
        source_table.columns,
        rows,
    )?;

    write_markdown_audit(&c.out.join("exact_matching_cids.md"), &out_table)?;
    write_json_audit(&c.out.join("exact_matching_cids.json"), &out_table)?;
    Ok(())
}

/// Execute one of the four audit binaries in-process without calling `std::process::exit`.
/// Returns `Ok(Some(artifact_count))` for metadata-driven commands, or `Ok(None)` for `make_exact_md`.
pub fn run_binary(name: &str, args: &[String]) -> Result<Option<usize>> {
    let c = parse_config(args)?;
    fs::create_dir_all(&c.out)
        .with_context(|| format!("failed to create output directory {}", c.out.display()))?;
    if name == "make_exact_md" {
        run_make_exact_md(&c)?;
        return Ok(None);
    }
    let artifacts = load_artifacts(&c)?;
    match name {
        "run_ipfs_cid_audit" => run_ipfs_cid_audit(&c, &artifacts)?,
        "audit_cross_pr_cids" => run_cross_pr_audit(&c, &artifacts)?,
        "repo_wide_exact_cid_audit" => run_repo_wide_exact_audit(&c, &artifacts)?,
        other => bail!("unknown binary {other}"),
    }
    Ok(Some(artifacts.len()))
}

/// Binary entrypoint shared by the four executables under `src/bin/`.
pub fn entry(name: &str) {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|s| s == "--help" || s == "-h") {
        println!(
            "{name} --input metadata.json|jsonl [--exports pr_exports] [--out artifact-report] [--author faddat]\nmake_exact_md instead accepts --input cross_pr_matching_cids.tsv. Local files only; see README."
        );
        return;
    }
    match run_binary(name, &args) {
        Ok(Some(count)) => {
            let out_dir = parse_config(&args)
                .map(|c| c.out.display().to_string())
                .unwrap_or_else(|_| "artifact-report".to_owned());
            println!("Processed {count} local artifacts; reports: {out_dir}");
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("{err:#}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests;
