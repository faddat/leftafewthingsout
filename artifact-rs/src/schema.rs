use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, fs, path::Path};

/// Current schema version tag emitted in exported TSV, CSV, Markdown, and JSON audit records.
pub const AUDIT_SCHEMA_VERSION: &str = "lts-artifact/v1";

/// All audit schema versions accepted by the round-trip readers and validators.
pub const SUPPORTED_SCHEMA_VERSIONS: &[&str] = &[AUDIT_SCHEMA_VERSION];

const AUTHOR_CID_COLUMNS: &[&str] = &[
    "source",
    "ref",
    "path",
    "exact_cidv1",
    "norm_cidv1",
    "bytes",
    "norm_chars",
];

const MATCHING_CID_COLUMNS: &[&str] = &[
    "match_type",
    "faddat_source",
    "faddat_ref",
    "faddat_path",
    "other_source",
    "other_path",
    "exact_cidv1",
    "norm_cidv1",
    "bytes",
    "norm_chars",
];

const CROSS_PR_COLUMNS: &[&str] = &[
    "match_type",
    "pid",
    "path",
    "faddat_pr",
    "faddat_state",
    "faddat_created",
    "other_author",
    "other_pr",
    "other_state",
    "other_created",
    "exact_cidv1",
    "norm_cidv1",
    "bytes",
    "norm_chars",
];

const REPO_WIDE_EXACT_COLUMNS: &[&str] = &[
    "cid",
    "bytes",
    "path",
    "first_author",
    "first_pr",
    "first_state",
    "first_created",
    "second_author",
    "second_pr",
    "second_state",
    "second_created",
    "blob_oid",
];

const REPO_WIDE_SUMMARY_COLUMNS: &[&str] = &[
    "Second submitter",
    "Matches >=1000 bytes",
    "All matches",
    "Largest bytes",
    "Merged >=1000 bytes",
];

/// Built-in audit report kinds with known tabular column schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditReportKind {
    AuthorCids,
    MatchingCids,
    CrossPrMatchingCids,
    RepoWideExactMatches,
    RepoWideSummary,
    ExactMatchingMarkdown,
}

impl AuditReportKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AuthorCids => "author_cids",
            Self::MatchingCids => "matching_cids",
            Self::CrossPrMatchingCids => "cross_pr_matching_cids",
            Self::RepoWideExactMatches => "repo_wide_exact_matches",
            Self::RepoWideSummary => "repo_wide_summary",
            Self::ExactMatchingMarkdown => "exact_matching_markdown",
        }
    }

    pub fn from_str_opt(value: &str) -> Option<Self> {
        match value {
            "author_cids" => Some(Self::AuthorCids),
            "matching_cids" => Some(Self::MatchingCids),
            "cross_pr_matching_cids" => Some(Self::CrossPrMatchingCids),
            "repo_wide_exact_matches" => Some(Self::RepoWideExactMatches),
            "repo_wide_summary" => Some(Self::RepoWideSummary),
            "exact_matching_markdown" => Some(Self::ExactMatchingMarkdown),
            _ => None,
        }
    }

    pub fn expected_columns(&self) -> &'static [&'static str] {
        match self {
            Self::AuthorCids => AUTHOR_CID_COLUMNS,
            Self::MatchingCids => MATCHING_CID_COLUMNS,
            Self::CrossPrMatchingCids | Self::ExactMatchingMarkdown => CROSS_PR_COLUMNS,
            Self::RepoWideExactMatches => REPO_WIDE_EXACT_COLUMNS,
            Self::RepoWideSummary => REPO_WIDE_SUMMARY_COLUMNS,
        }
    }
}

/// Schema-versioned tabular audit record shared across TSV, CSV, Markdown, and JSON exports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditTable {
    pub schema_version: String,
    pub report_kind: String,
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl AuditTable {
    /// Construct and validate a table for a known built-in report kind.
    pub fn new(
        kind: AuditReportKind,
        title: impl Into<String>,
        rows: Vec<Vec<String>>,
    ) -> Result<Self> {
        let table = Self {
            schema_version: AUDIT_SCHEMA_VERSION.to_owned(),
            report_kind: kind.as_str().to_owned(),
            title: title.into(),
            columns: kind
                .expected_columns()
                .iter()
                .map(|c| (*c).to_owned())
                .collect(),
            rows,
        };
        table.validate()?;
        Ok(table)
    }

    /// Construct and validate a table with explicit columns.
    pub fn custom(
        report_kind: impl Into<String>,
        title: impl Into<String>,
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    ) -> Result<Self> {
        let table = Self {
            schema_version: AUDIT_SCHEMA_VERSION.to_owned(),
            report_kind: report_kind.into(),
            title: title.into(),
            columns,
            rows,
        };
        table.validate()?;
        Ok(table)
    }

    /// Validate schema version, column integrity, row widths, and known typed columns.
    pub fn validate(&self) -> Result<()> {
        validate_audit_table(self)
    }
}

/// Verify that `version` is a supported audit schema version.
pub fn validate_schema_version(version: &str) -> Result<()> {
    if SUPPORTED_SCHEMA_VERSIONS.contains(&version) {
        Ok(())
    } else {
        bail!(
            "unsupported audit schema_version {version:?}; supported versions: {:?}",
            SUPPORTED_SCHEMA_VERSIONS
        )
    }
}

/// Validate an [`AuditTable`] for schema version, column invariants, row widths, and typed fields.
pub fn validate_audit_table(table: &AuditTable) -> Result<()> {
    validate_schema_version(&table.schema_version)?;
    if table.report_kind.trim().is_empty() {
        bail!("audit table report_kind must not be empty");
    }
    if table.columns.is_empty() {
        bail!("audit table must have at least one column");
    }

    let mut seen_cols = HashSet::with_capacity(table.columns.len());
    for col in &table.columns {
        if col.trim().is_empty() {
            bail!("audit table contains an empty column name");
        }
        if !seen_cols.insert(col.as_str()) {
            bail!("audit table contains duplicate column {col:?}");
        }
    }

    if let Some(kind) = AuditReportKind::from_str_opt(&table.report_kind) {
        if kind == AuditReportKind::ExactMatchingMarkdown {
            for required in ["match_type", "bytes", "other_created", "other_pr"] {
                if !table.columns.iter().any(|c| c == required) {
                    bail!(
                        "report_kind {} missing required column {required:?}",
                        kind.as_str()
                    );
                }
            }
        } else {
            let expected: Vec<String> = kind
                .expected_columns()
                .iter()
                .map(|c| (*c).to_owned())
                .collect();
            if table.columns != expected {
                bail!(
                    "column mismatch for report_kind {}: expected {:?}, got {:?}",
                    kind.as_str(),
                    expected,
                    table.columns
                );
            }
        }
    }

    for (row_idx, row) in table.rows.iter().enumerate() {
        if row.len() != table.columns.len() {
            bail!(
                "row {row_idx} width mismatch: expected {} columns, got {}",
                table.columns.len(),
                row.len()
            );
        }
        for (col, val) in table.columns.iter().zip(row.iter()) {
            validate_cell_value(col, val)
                .with_context(|| format!("invalid value in row {row_idx}, column {col:?}"))?;
        }
    }

    Ok(())
}

fn validate_cell_value(column: &str, value: &str) -> Result<()> {
    match column {
        "bytes"
        | "norm_chars"
        | "Matches >=1000 bytes"
        | "All matches"
        | "Largest bytes"
        | "Merged >=1000 bytes" => {
            value
                .parse::<usize>()
                .with_context(|| format!("expected unsigned integer, got {value:?}"))?;
        }
        "faddat_pr" | "other_pr" | "first_pr" | "second_pr" => {
            value
                .parse::<u64>()
                .with_context(|| format!("expected u64 PR number, got {value:?}"))?;
        }
        "match_type" if value != "EXACT" && value != "NORMALIZED" => {
            bail!("expected EXACT or NORMALIZED, got {value:?}");
        }
        "exact_cidv1" | "norm_cidv1" | "cid" if !is_valid_cidv1_base32(value) => {
            bail!("expected base32 CIDv1 starting with 'b', got {value:?}");
        }
        "blob_oid"
            if value.len() != 40
                || !value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            bail!("expected 40-char lowercase SHA-1 hex OID, got {value:?}");
        }
        _ => {}
    }
    Ok(())
}

fn is_valid_cidv1_base32(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('b') else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

/// Escape Markdown cell characters (`\`, `|`, and line breaks) for lossless table round-trips.
pub fn escape_markdown_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Unescape a Markdown cell produced by [`escape_markdown_cell`].
pub fn unescape_markdown_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('|') => out.push('|'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn split_markdown_row(line: &str) -> Result<Vec<String>> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .and_then(|s| s.strip_suffix('|'))
        .with_context(|| format!("malformed markdown table row: {line:?}"))?;

    let mut cells = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push('\\');
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '|' {
            cells.push(unescape_markdown_cell(current.trim()));
            current.clear();
        } else {
            current.push(ch);
        }
    }
    if escaped {
        current.push('\\');
    }
    cells.push(unescape_markdown_cell(current.trim()));
    Ok(cells)
}

fn parse_metadata_kv(text: &str) -> (Option<String>, Option<String>) {
    let mut schema_version = None;
    let mut report_kind = None;
    for part in text.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=').or_else(|| part.split_once(':')) {
            match k.trim() {
                "schema_version" => schema_version = Some(v.trim().to_owned()),
                "report_kind" => report_kind = Some(v.trim().to_owned()),
                _ => {}
            }
        }
    }
    (schema_version, report_kind)
}

/// Strip leading `#` metadata comment lines from a TSV/CSV payload and validate any `schema_version` tag.
pub fn parse_delimited_preamble(content: &str) -> Result<(Option<String>, Option<String>, &str)> {
    let mut schema_version = None;
    let mut report_kind = None;
    let mut offset = 0usize;

    while offset < content.len() {
        let rest = &content[offset..];
        if !rest.starts_with('#') {
            break;
        }
        let line_len = rest.find('\n').map(|idx| idx + 1).unwrap_or(rest.len());
        let line = rest[..line_len].trim_end_matches(['\r', '\n']);
        let body = line.trim_start_matches('#').trim();
        let (sv, rk) = parse_metadata_kv(body);
        if let Some(v) = sv {
            validate_schema_version(&v)?;
            schema_version = Some(v);
        }
        if let Some(k) = rk {
            report_kind = Some(k);
        }
        offset += line_len;
    }

    Ok((schema_version, report_kind, &content[offset..]))
}

/// Render an [`AuditTable`] to a schema-tagged delimited string (TSV or CSV).
pub fn render_delimited_audit(delimiter: u8, table: &AuditTable) -> Result<String> {
    table.validate()?;
    let mut out = Vec::new();
    let preamble = format!(
        "# schema_version={}; report_kind={}\n",
        table.schema_version, table.report_kind
    );
    out.extend_from_slice(preamble.as_bytes());
    {
        let mut writer = csv::WriterBuilder::new()
            .delimiter(delimiter)
            .from_writer(&mut out);
        writer.write_record(&table.columns)?;
        for row in &table.rows {
            writer.write_record(row)?;
        }
        writer.flush()?;
    }
    String::from_utf8(out).context("delimited audit output was not valid UTF-8")
}

/// Parse a delimited (TSV or CSV) audit string into a validated [`AuditTable`].
pub fn parse_delimited_audit(
    content: &str,
    delimiter: u8,
    require_schema_tag: bool,
) -> Result<AuditTable> {
    let (schema_version, report_kind, body) = parse_delimited_preamble(content)?;
    let schema_version = match schema_version {
        Some(v) => v,
        None if require_schema_tag => {
            bail!("missing required `# schema_version=...` header in delimited audit record")
        }
        None => AUDIT_SCHEMA_VERSION.to_owned(),
    };
    let report_kind = report_kind.unwrap_or_else(|| "untagged".to_owned());

    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .from_reader(body.as_bytes());
    let headers: Vec<String> = reader.headers()?.iter().map(str::to_owned).collect();
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record?;
        rows.push(record.iter().map(str::to_owned).collect());
    }

    let table = AuditTable {
        schema_version,
        report_kind,
        title: String::new(),
        columns: headers,
        rows,
    };
    table.validate()?;
    Ok(table)
}

/// Write a schema-tagged TSV audit file.
pub fn write_tsv_audit(path: &Path, table: &AuditTable) -> Result<()> {
    let rendered = render_delimited_audit(b'\t', table)?;
    fs::write(path, rendered).with_context(|| format!("failed to write TSV {}", path.display()))
}

/// Read and validate a schema-tagged TSV audit file (requires `# schema_version=...`).
pub fn read_tsv_audit(path: &Path) -> Result<AuditTable> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read TSV {}", path.display()))?;
    parse_delimited_audit(&content, b'\t', true)
        .with_context(|| format!("invalid TSV audit record {}", path.display()))
}

/// Read and validate a TSV audit file, allowing legacy untagged files while still rejecting
/// unrecognized `schema_version` headers.
pub fn read_tsv_audit_compat(path: &Path) -> Result<AuditTable> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read TSV {}", path.display()))?;
    parse_delimited_audit(&content, b'\t', false)
        .with_context(|| format!("invalid TSV audit record {}", path.display()))
}

/// Write a schema-tagged CSV audit file.
pub fn write_csv_audit(path: &Path, table: &AuditTable) -> Result<()> {
    let rendered = render_delimited_audit(b',', table)?;
    fs::write(path, rendered).with_context(|| format!("failed to write CSV {}", path.display()))
}

/// Read and validate a schema-tagged CSV audit file.
pub fn read_csv_audit(path: &Path) -> Result<AuditTable> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read CSV {}", path.display()))?;
    parse_delimited_audit(&content, b',', true)
        .with_context(|| format!("invalid CSV audit record {}", path.display()))
}

/// Round-trip validate a table through TSV serialization and parsing.
pub fn validate_tsv_round_trip(table: &AuditTable) -> Result<AuditTable> {
    let rendered = render_delimited_audit(b'\t', table)?;
    let parsed = parse_delimited_audit(&rendered, b'\t', true)?;
    verify_tabular_equality(table, &parsed, "TSV")?;
    Ok(parsed)
}

/// Round-trip validate a table through CSV serialization and parsing.
pub fn validate_csv_round_trip(table: &AuditTable) -> Result<AuditTable> {
    let rendered = render_delimited_audit(b',', table)?;
    let parsed = parse_delimited_audit(&rendered, b',', true)?;
    verify_tabular_equality(table, &parsed, "CSV")?;
    Ok(parsed)
}

/// Render an [`AuditTable`] to a schema-tagged Markdown report.
pub fn render_markdown_audit(table: &AuditTable) -> Result<String> {
    table.validate()?;
    let title = if table.title.is_empty() {
        table.report_kind.as_str()
    } else {
        table.title.as_str()
    };
    let mut text = format!(
        "<!-- schema_version: {}; report_kind: {} -->\n# {title}\n\nLocal snapshot report; {} matching rows. Identical bytes do not establish authorship, derivation, or misconduct. Normalized matches use a text heuristic, not Lean semantic equivalence.\n\n",
        table.schema_version,
        table.report_kind,
        table.rows.len()
    );
    text.push_str(&format!(
        "| {} |\n| {} |\n",
        table
            .columns
            .iter()
            .map(|c| escape_markdown_cell(c))
            .collect::<Vec<_>>()
            .join(" | "),
        vec!["---"; table.columns.len()].join(" | ")
    ));
    for row in &table.rows {
        text.push_str(&format!(
            "| {} |\n",
            row.iter()
                .map(|cell| escape_markdown_cell(cell))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    Ok(text)
}

/// Write a schema-tagged Markdown audit report.
pub fn write_markdown_audit(path: &Path, table: &AuditTable) -> Result<()> {
    let rendered = render_markdown_audit(table)?;
    fs::write(path, rendered)
        .with_context(|| format!("failed to write Markdown report {}", path.display()))
}

/// Parse one or more schema-tagged Markdown audit sections from a report string.
pub fn parse_markdown_audits(content: &str) -> Result<Vec<AuditTable>> {
    let lines: Vec<&str> = content.lines().collect();
    let mut tables = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        let Some(inner) = trimmed
            .strip_prefix("<!--")
            .and_then(|s| s.strip_suffix("-->"))
        else {
            i += 1;
            continue;
        };

        let (schema_version, report_kind) = parse_metadata_kv(inner.trim());
        let Some(schema_version) = schema_version else {
            i += 1;
            continue;
        };
        validate_schema_version(&schema_version)?;
        let report_kind = report_kind.context("markdown schema comment missing report_kind")?;
        i += 1;

        let mut title = String::new();
        while i < lines.len() {
            let line = lines[i].trim();
            if line.starts_with("<!--") {
                bail!("markdown section {report_kind:?} ended before table header");
            }
            if let Some(h) = line.strip_prefix("# ") {
                if title.is_empty() {
                    title = h.trim().to_owned();
                }
                i += 1;
                continue;
            }
            if line.starts_with('|') {
                break;
            }
            i += 1;
        }

        if i >= lines.len() || !lines[i].trim().starts_with('|') {
            bail!("markdown section {report_kind:?} missing table header");
        }

        let columns = split_markdown_row(lines[i])?;
        i += 1;

        if i >= lines.len() || !lines[i].trim().starts_with('|') {
            bail!("markdown section {report_kind:?} missing table separator row");
        }
        let separator = split_markdown_row(lines[i])?;
        if separator.len() != columns.len()
            || !separator
                .iter()
                .all(|cell| !cell.is_empty() && cell.chars().all(|c| c == '-' || c == ':'))
        {
            bail!("markdown section {report_kind:?} has invalid table separator row");
        }
        i += 1;

        let mut rows = Vec::new();
        while i < lines.len() && lines[i].trim().starts_with('|') {
            rows.push(split_markdown_row(lines[i])?);
            i += 1;
        }

        let table = AuditTable {
            schema_version,
            report_kind,
            title,
            columns,
            rows,
        };
        table.validate()?;
        tables.push(table);
    }

    if tables.is_empty() {
        bail!("markdown report contains no schema-versioned audit table");
    }
    Ok(tables)
}

/// Read all schema-tagged audit tables from a Markdown report file.
pub fn read_markdown_audits(path: &Path) -> Result<Vec<AuditTable>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read Markdown report {}", path.display()))?;
    parse_markdown_audits(&content)
        .with_context(|| format!("invalid Markdown audit report {}", path.display()))
}

/// Read a single-table schema-tagged Markdown audit report file.
pub fn read_markdown_audit(path: &Path) -> Result<AuditTable> {
    let mut tables = read_markdown_audits(path)?;
    if tables.len() != 1 {
        bail!(
            "expected 1 audit table in {}, found {}",
            path.display(),
            tables.len()
        );
    }
    tables
        .pop()
        .context("expected single audit table in markdown report")
}

/// Round-trip validate an [`AuditTable`] through Markdown rendering and parsing.
pub fn validate_markdown_round_trip(table: &AuditTable) -> Result<AuditTable> {
    let rendered = render_markdown_audit(table)?;
    let mut parsed = parse_markdown_audits(&rendered)?;
    if parsed.len() != 1 {
        bail!(
            "markdown round-trip produced {} tables instead of 1",
            parsed.len()
        );
    }
    let parsed = parsed
        .pop()
        .context("markdown round-trip produced empty table list")?;
    verify_tabular_equality(table, &parsed, "Markdown")?;
    if !table.title.is_empty() && parsed.title != table.title {
        bail!(
            "Markdown round-trip title mismatch: expected {:?}, got {:?}",
            table.title,
            parsed.title
        );
    }
    Ok(parsed)
}

/// Serialize an [`AuditTable`] to a schema-versioned JSON [`Value`].
pub fn table_to_json(table: &AuditTable) -> Result<Value> {
    table.validate()?;
    let mut records = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let mut obj = Map::with_capacity(table.columns.len());
        for (col, val) in table.columns.iter().zip(row.iter()) {
            obj.insert(col.clone(), Value::String(val.clone()));
        }
        records.push(Value::Object(obj));
    }
    Ok(json!({
        "schema_version": table.schema_version,
        "report_kind": table.report_kind,
        "title": table.title,
        "row_count": table.rows.len(),
        "columns": table.columns,
        "records": records,
    }))
}

/// Parse and validate a schema-versioned JSON [`Value`] into an [`AuditTable`].
pub fn table_from_json(value: &Value) -> Result<AuditTable> {
    let obj = value
        .as_object()
        .context("JSON audit record must be a JSON object")?;
    let schema_version = obj
        .get("schema_version")
        .and_then(Value::as_str)
        .context("JSON audit record missing string field \"schema_version\"")?
        .to_owned();
    validate_schema_version(&schema_version)?;

    let report_kind = obj
        .get("report_kind")
        .and_then(Value::as_str)
        .context("JSON audit record missing string field \"report_kind\"")?
        .to_owned();
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    let columns_val = obj
        .get("columns")
        .and_then(Value::as_array)
        .context("JSON audit record missing array field \"columns\"")?;
    let mut columns = Vec::with_capacity(columns_val.len());
    for col in columns_val {
        let s = col
            .as_str()
            .context("JSON audit \"columns\" entries must be strings")?;
        columns.push(s.to_owned());
    }

    let records_val = obj
        .get("records")
        .and_then(Value::as_array)
        .context("JSON audit record missing array field \"records\"")?;

    if let Some(declared) = obj.get("row_count").and_then(Value::as_u64) {
        if declared as usize != records_val.len() {
            bail!(
                "JSON audit row_count mismatch: declared {declared}, actual {}",
                records_val.len()
            );
        }
    }

    let mut rows = Vec::with_capacity(records_val.len());
    for (idx, rec) in records_val.iter().enumerate() {
        let map = rec
            .as_object()
            .with_context(|| format!("JSON audit record[{idx}] must be an object"))?;
        if map.len() != columns.len() {
            bail!(
                "JSON audit record[{idx}] has {} keys, expected {} columns",
                map.len(),
                columns.len()
            );
        }
        let mut row = Vec::with_capacity(columns.len());
        for col in &columns {
            let cell = map
                .get(col)
                .and_then(Value::as_str)
                .with_context(|| format!("JSON audit record[{idx}] missing string column {col:?}"))?;
            row.push(cell.to_owned());
        }
        rows.push(row);
    }

    let table = AuditTable {
        schema_version,
        report_kind,
        title,
        columns,
        rows,
    };
    table.validate()?;
    Ok(table)
}

/// Write a schema-versioned JSON audit file.
pub fn write_json_audit(path: &Path, table: &AuditTable) -> Result<()> {
    let value = table_to_json(table)?;
    let mut text = serde_json::to_string_pretty(&value)?;
    text.push('\n');
    fs::write(path, text)
        .with_context(|| format!("failed to write JSON audit record {}", path.display()))
}

/// Read and validate a schema-versioned JSON audit file.
pub fn read_json_audit(path: &Path) -> Result<AuditTable> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read JSON audit record {}", path.display()))?;
    let value: Value = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse JSON audit record {}", path.display()))?;
    table_from_json(&value)
        .with_context(|| format!("invalid JSON audit record {}", path.display()))
}

/// Round-trip validate an [`AuditTable`] through JSON serialization and parsing.
pub fn validate_json_round_trip(table: &AuditTable) -> Result<AuditTable> {
    let serialized = serde_json::to_string(&table_to_json(table)?)?;
    let value: Value = serde_json::from_str(&serialized)?;
    let parsed = table_from_json(&value)?;
    verify_tabular_equality(table, &parsed, "JSON")?;
    if parsed.title != table.title {
        bail!(
            "JSON round-trip title mismatch: expected {:?}, got {:?}",
            table.title,
            parsed.title
        );
    }
    Ok(parsed)
}

fn verify_tabular_equality(
    expected: &AuditTable,
    actual: &AuditTable,
    format_name: &str,
) -> Result<()> {
    if actual.schema_version != expected.schema_version {
        bail!(
            "{format_name} round-trip schema_version mismatch: expected {:?}, got {:?}",
            expected.schema_version,
            actual.schema_version
        );
    }
    if actual.report_kind != expected.report_kind {
        bail!(
            "{format_name} round-trip report_kind mismatch: expected {:?}, got {:?}",
            expected.report_kind,
            actual.report_kind
        );
    }
    if actual.columns != expected.columns {
        bail!(
            "{format_name} round-trip columns mismatch: expected {:?}, got {:?}",
            expected.columns,
            actual.columns
        );
    }
    if actual.rows != expected.rows {
        bail!(
            "{format_name} round-trip rows mismatch: expected {} rows, got {} rows",
            expected.rows.len(),
            actual.rows.len()
        );
    }
    Ok(())
}
