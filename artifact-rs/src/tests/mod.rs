use crate::{
    compare_sha256_bytes, compare_sha256_files, compute_cidv1, extract_problem_id, git_blob_oid,
    guess_artifact_path, load_artifacts, normalize_lean_source, parse_config, read_csv_audit,
    read_json_audit, read_markdown_audit, read_markdown_audits, read_tsv_audit,
    read_tsv_audit_compat, run_binary, run_cross_pr_audit, run_ipfs_cid_audit, run_make_exact_md,
    run_repo_wide_exact_audit,
    schema::{
        escape_markdown_cell, parse_delimited_audit, parse_markdown_audits, render_delimited_audit,
        render_markdown_audit, unescape_markdown_cell,
    },
    sha256_file, sha256_hex, table_from_json, table_to_json, validate_audit_table,
    validate_csv_round_trip, validate_json_round_trip, validate_markdown_round_trip,
    validate_schema_version, validate_tsv_round_trip, verify_file_sha256, write_csv_audit,
    write_json_audit, write_markdown_audit, write_tsv_audit, AuditReportKind, AuditTable, Config,
    AUDIT_SCHEMA_VERSION,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures")
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy fixture file");
        }
    }
}

fn fixture_workspace() -> (TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = TempDir::new().expect("create temp workspace");
    let src = fixtures_dir();
    let meta = tmp.path().join("metadata.json");
    fs::copy(src.join("metadata.json"), &meta).expect("copy metadata.json");
    let exports = tmp.path().join("pr_exports");
    copy_dir_recursive(&src.join("pr_exports"), &exports);
    let out = tmp.path().join("out");
    fs::create_dir_all(&out).expect("create out dir");
    (tmp, meta, exports, out)
}

#[test]
fn known_cryptographic_vectors_sha256_cidv1_git_blob() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        compute_cidv1(b"").expect("empty cidv1"),
        "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku"
    );
    assert_eq!(
        git_blob_oid(b""),
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    );
}

#[test]
fn sha256_checksum_comparison_and_verification() {
    let tmp = TempDir::new().expect("tempdir");
    let file_a = tmp.path().join("a.lean");
    let file_b = tmp.path().join("b.lean");
    let file_c = tmp.path().join("c.lean");
    fs::write(&file_a, b"theorem t : True := trivial\n").expect("write a");
    fs::write(&file_b, b"theorem t : True := trivial\n").expect("write b");
    fs::write(&file_c, b"theorem t : True := by trivial\n").expect("write c");

    assert!(compare_sha256_bytes(b"hello", b"hello"));
    assert!(!compare_sha256_bytes(b"hello", b"world"));

    assert!(compare_sha256_files(&file_a, &file_b).expect("compare a & b"));
    assert!(!compare_sha256_files(&file_a, &file_c).expect("compare a & c"));

    let digest_a = sha256_file(&file_a).expect("sha256 a");
    verify_file_sha256(&file_a, &digest_a).expect("lowercase digest matches");
    verify_file_sha256(&file_a, &digest_a.to_uppercase()).expect("uppercase digest matches");

    let mismatch = verify_file_sha256(&file_c, &digest_a)
        .expect_err("different bytes must fail checksum verification");
    assert!(mismatch.to_string().contains("SHA-256 mismatch"));

    let malformed = verify_file_sha256(&file_a, "not-a-hex-digest")
        .expect_err("malformed hex must be rejected");
    assert!(malformed.to_string().contains("64-character hex"));

    let missing = sha256_file(&tmp.path().join("does_not_exist.lean"))
        .expect_err("missing file must error");
    assert!(missing.to_string().contains("does_not_exist.lean"));
}

#[test]
fn lean_normalization_handles_nested_comments_strings_and_trailing_backslash() {
    let raw = "/- outer /- nested -/ still outer -/\n-- line comment\ndef s := \"a \\\" -- kept\"\ntheorem x : 1 = 1 := by\n  rfl\n";
    let norm = String::from_utf8(normalize_lean_source(raw)).expect("utf8");
    assert_eq!(norm, "def s := \"a \\\" -- kept\" theorem x : 1 = 1 := by rfl");

    // Regression test for trailing backslash inside an unclosed string (previously used Option::unwrap).
    let edge = "def broken := \"trailing\\";
    let edge_norm = String::from_utf8(normalize_lean_source(edge)).expect("utf8");
    assert_eq!(edge_norm, "def broken := \"trailing\\");
}

#[test]
fn problem_id_extraction_and_path_inference() {
    assert_eq!(
        extract_problem_id("proof: Alpha.1").expect("pid"),
        Some("Alpha.1".to_owned())
    );
    assert_eq!(
        extract_problem_id("STATEMENT: Gamma.2").expect("pid"),
        Some("Gamma.2".to_owned())
    );
    assert_eq!(
        extract_problem_id("reduction: Beta.R12 extra notes").expect("pid"),
        Some("Beta.R12".to_owned())
    );
    assert_eq!(
        extract_problem_id("[batch] multiple items").expect("pid"),
        None
    );
    assert_eq!(extract_problem_id("   ").expect("pid"), None);

    assert_eq!(
        guess_artifact_path("statement: Gamma.2", "Gamma.2").expect("path"),
        "statements/Gamma.2.lean"
    );
    assert_eq!(
        guess_artifact_path("reduction: Beta.R12", "Beta.R12").expect("path"),
        "reductions/Beta.R12.lean"
    );
    assert_eq!(
        guess_artifact_path("proof: Alpha.1", "Alpha.1").expect("path"),
        "proofs/Alpha.1.lean"
    );
}

#[test]
fn schema_round_trips_tsv_csv_markdown_and_json() {
    let cid = compute_cidv1(b"sample").expect("cid");
    let ncid = compute_cidv1(b"norm").expect("ncid");
    let table = AuditTable::new(
        AuditReportKind::MatchingCids,
        "Round-trip audit report",
        vec![vec![
            "EXACT".into(),
            "src, with \"quotes\" | pipe \\ slash".into(),
            "PR#42".into(),
            "proofs/Alpha.1.lean".into(),
            "#leading-hash-source".into(),
            "proofs/Alpha.1.lean".into(),
            cid.clone(),
            ncid.clone(),
            "6".into(),
            "4".into(),
        ]],
    )
    .expect("valid table");

    // In-memory round-trips across all four formats.
    let tsv_rt = validate_tsv_round_trip(&table).expect("TSV round-trip");
    assert_eq!(tsv_rt.schema_version, AUDIT_SCHEMA_VERSION);
    assert_eq!(tsv_rt.rows, table.rows);

    let csv_rt = validate_csv_round_trip(&table).expect("CSV round-trip");
    assert_eq!(csv_rt.schema_version, AUDIT_SCHEMA_VERSION);
    assert_eq!(csv_rt.rows, table.rows);

    let md_rt = validate_markdown_round_trip(&table).expect("Markdown round-trip");
    assert_eq!(md_rt.schema_version, AUDIT_SCHEMA_VERSION);
    assert_eq!(md_rt.title, table.title);
    assert_eq!(md_rt.rows, table.rows);

    let json_rt = validate_json_round_trip(&table).expect("JSON round-trip");
    assert_eq!(json_rt, table);

    // On-disk round-trips in a TempDir.
    let tmp = TempDir::new().expect("tempdir");
    let tsv_path = tmp.path().join("audit.tsv");
    let csv_path = tmp.path().join("audit.csv");
    let md_path = tmp.path().join("audit.md");
    let json_path = tmp.path().join("audit.json");

    write_tsv_audit(&tsv_path, &table).expect("write tsv");
    write_csv_audit(&csv_path, &table).expect("write csv");
    write_markdown_audit(&md_path, &table).expect("write md");
    write_json_audit(&json_path, &table).expect("write json");

    assert_eq!(read_tsv_audit(&tsv_path).expect("read tsv").rows, table.rows);
    assert_eq!(read_csv_audit(&csv_path).expect("read csv").rows, table.rows);
    assert_eq!(read_markdown_audit(&md_path).expect("read md"), table);
    assert_eq!(read_json_audit(&json_path).expect("read json"), table);

    // Verify leading `#` inside data cells (first column) is NOT stripped as a comment!
    let hash_row_table = AuditTable::custom(
        "custom_notes",
        "Notes",
        vec!["col_a".into(), "col_b".into()],
        vec![vec!["#not-a-comment".into(), "value".into()]],
    )
    .expect("valid custom table");
    let hash_rt = validate_tsv_round_trip(&hash_row_table).expect("hash-prefixed row round-trip");
    assert_eq!(hash_rt.rows, hash_row_table.rows);

    // Escape/unescape property check.
    let tricky = "a | b \\ c \\| d \\\\ e";
    assert_eq!(unescape_markdown_cell(&escape_markdown_cell(tricky)), tricky);
}

#[test]
fn schema_validation_rejects_corrupt_and_unsupported_records() {
    assert!(validate_schema_version(AUDIT_SCHEMA_VERSION).is_ok());
    assert!(validate_schema_version("lts-artifact/v999").is_err());

    // Unsupported version in TSV, Markdown, JSON.
    let bad_tsv = "# schema_version=lts-artifact/v999; report_kind=custom\ncol\nval\n";
    assert!(parse_delimited_audit(bad_tsv, b'\t', true).is_err());
    assert!(parse_delimited_audit(bad_tsv, b'\t', false).is_err());

    // Missing schema header fails strict reader, succeeds compat reader.
    let legacy_tsv = "col_a\tcol_b\nv1\tv2\n";
    assert!(parse_delimited_audit(legacy_tsv, b'\t', true).is_err());
    let compat = parse_delimited_audit(legacy_tsv, b'\t', false).expect("compat legacy tsv");
    assert_eq!(compat.rows, vec![vec!["v1".to_owned(), "v2".to_owned()]]);

    // Wrong column list for built-in report kind.
    let bad_cols = AuditTable {
        schema_version: AUDIT_SCHEMA_VERSION.to_owned(),
        report_kind: AuditReportKind::AuthorCids.as_str().to_owned(),
        title: "bad".into(),
        columns: vec!["source".into()],
        rows: vec![],
    };
    assert!(validate_audit_table(&bad_cols).is_err());

    // Row width mismatch.
    let bad_width = AuditTable {
        schema_version: AUDIT_SCHEMA_VERSION.to_owned(),
        report_kind: "custom".into(),
        title: "bad".into(),
        columns: vec!["a".into(), "b".into()],
        rows: vec![vec!["only_one".into()]],
    };
    assert!(validate_audit_table(&bad_width).is_err());

    // Invalid typed column values.
    let cid = compute_cidv1(b"x").expect("cid");
    let bad_match_type = AuditTable::new(
        AuditReportKind::MatchingCids,
        "bad match type",
        vec![vec![
            "FUZZY".into(),
            "s1".into(),
            "PR#1".into(),
            "proofs/A.lean".into(),
            "s2".into(),
            "proofs/A.lean".into(),
            cid.clone(),
            cid.clone(),
            "1".into(),
            "1".into(),
        ]],
    );
    assert!(bad_match_type.is_err());

    let bad_blob_oid = AuditTable::new(
        AuditReportKind::RepoWideExactMatches,
        "bad blob oid",
        vec![vec![
            cid,
            "10".into(),
            "proofs/A.lean".into(),
            "alice".into(),
            "1".into(),
            "MERGED".into(),
            "2026-01-01T00:00:00Z".into(),
            "bob".into(),
            "2".into(),
            "OPEN".into(),
            "2026-01-02T00:00:00Z".into(),
            "not-a-sha1".into(),
        ]],
    );
    assert!(bad_blob_oid.is_err());

    // JSON row_count mismatch.
    let bad_json = json!({
        "schema_version": AUDIT_SCHEMA_VERSION,
        "report_kind": "custom",
        "title": "t",
        "row_count": 2,
        "columns": ["a"],
        "records": [{ "a": "1" }]
    });
    assert!(table_from_json(&bad_json).is_err());

    // Markdown without schema comment fails.
    assert!(parse_markdown_audits("# No schema\n\n| a |\n| --- |\n| 1 |\n").is_err());

    // Ensure render helpers refuse invalid tables as well.
    assert!(render_delimited_audit(b'\t', &bad_width).is_err());
    assert!(render_markdown_audit(&bad_width).is_err());
    assert!(table_to_json(&bad_width).is_err());
}

#[test]
fn duplicate_detection_and_golden_fixtures_end_to_end() {
    let (_tmp, meta, exports, out) = fixture_workspace();
    let cfg = Config {
        input: meta,
        out: out.clone(),
        exports,
        author: "faddat".to_owned(),
    };

    // 9 metadata entries: 1 duplicate (PR 102) + 1 skipped [batch] (PR 107) => 7 loaded artifacts.
    let artifacts = load_artifacts(&cfg).expect("load fixture artifacts");
    assert_eq!(artifacts.len(), 7);

    // Verify exact duplicates share SHA-256 while normalized-only duplicates differ in raw SHA-256.
    let pr101 = artifacts.iter().find(|a| a.n == 101).expect("PR 101");
    let pr102 = artifacts.iter().find(|a| a.n == 102).expect("PR 102");
    let pr103 = artifacts.iter().find(|a| a.n == 103).expect("PR 103");
    let pr104 = artifacts.iter().find(|a| a.n == 104).expect("PR 104");
    assert_eq!(pr101.sha256, pr102.sha256);
    assert_eq!(pr101.cid, pr102.cid);
    assert_ne!(pr103.sha256, pr104.sha256);
    assert_ne!(pr103.cid, pr104.cid);
    assert_eq!(pr103.ncid, pr104.ncid);

    // 1. run_ipfs_cid_audit
    run_ipfs_cid_audit(&cfg, &artifacts).expect("run_ipfs_cid_audit");
    let faddat_cids = read_tsv_audit(&out.join("faddat_cids.tsv")).expect("read faddat_cids.tsv");
    let others_cids = read_tsv_audit(&out.join("others_cids.tsv")).expect("read others_cids.tsv");
    assert_eq!(faddat_cids.rows.len(), 3);
    assert_eq!(others_cids.rows.len(), 4);

    let matching_tsv = read_tsv_audit(&out.join("matching_cids.tsv")).expect("read matching TSV");
    let matching_md =
        read_markdown_audit(&out.join("matching_cids_report.md")).expect("read matching MD");
    let matching_json =
        read_json_audit(&out.join("matching_cids.json")).expect("read matching JSON");
    assert_eq!(matching_tsv.rows.len(), 3);
    assert_eq!(matching_tsv.rows[0][0], "EXACT");
    assert_eq!(matching_tsv.rows[1][0], "NORMALIZED");
    assert_eq!(matching_tsv.rows[2][0], "EXACT");
    assert_eq!(matching_md.rows, matching_tsv.rows);
    assert_eq!(matching_json.rows, matching_tsv.rows);

    // 2. audit_cross_pr_cids
    run_cross_pr_audit(&cfg, &artifacts).expect("run_cross_pr_audit");
    let cross_tsv =
        read_tsv_audit(&out.join("cross_pr_matching_cids.tsv")).expect("read cross_pr TSV");
    let cross_md =
        read_markdown_audit(&out.join("cross_pr_matching_cids.md")).expect("read cross_pr MD");
    let cross_json =
        read_json_audit(&out.join("cross_pr_matching_cids.json")).expect("read cross_pr JSON");
    assert_eq!(cross_tsv.rows.len(), 3);
    assert_eq!(cross_md.rows, cross_tsv.rows);
    assert_eq!(cross_json.rows, cross_tsv.rows);

    // 3. make_exact_md (filters EXACT rows and sorts descending by bytes: Gamma.2 > Alpha.1)
    let exact_cfg = Config {
        input: out.join("cross_pr_matching_cids.tsv"),
        out: out.clone(),
        exports: cfg.exports.clone(),
        author: "faddat".to_owned(),
    };
    run_make_exact_md(&exact_cfg).expect("run_make_exact_md");
    let exact_md =
        read_markdown_audit(&out.join("exact_matching_cids.md")).expect("read exact MD");
    let exact_json =
        read_json_audit(&out.join("exact_matching_cids.json")).expect("read exact JSON");
    assert_eq!(exact_md.rows.len(), 2);
    assert_eq!(exact_md.rows[0][1], "Gamma.2");
    assert_eq!(exact_md.rows[1][1], "Alpha.1");
    assert_eq!(exact_json.rows, exact_md.rows);

    // Also verify make_exact_md supports legacy untagged TSV (no `# schema_version=...` line).
    let legacy_in = out.join("legacy_cross_pr.tsv");
    let tagged_text = fs::read_to_string(out.join("cross_pr_matching_cids.tsv")).expect("read tsv");
    let untagged_text = tagged_text
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&legacy_in, untagged_text).expect("write legacy tsv");
    assert!(read_tsv_audit(&legacy_in).is_err());
    let legacy_parsed = read_tsv_audit_compat(&legacy_in).expect("compat read legacy tsv");
    assert_eq!(legacy_parsed.rows, cross_tsv.rows);
    let tagged_compat = read_tsv_audit_compat(&out.join("cross_pr_matching_cids.tsv"))
        .expect("compat read tagged tsv");
    assert_eq!(tagged_compat.rows, cross_tsv.rows);
    let legacy_out = out.join("legacy_out");
    fs::create_dir_all(&legacy_out).expect("mkdir legacy_out");
    run_make_exact_md(&Config {
        input: legacy_in,
        out: legacy_out.clone(),
        exports: cfg.exports.clone(),
        author: "faddat".to_owned(),
    })
    .expect("make_exact_md on legacy TSV");
    let legacy_md =
        read_markdown_audit(&legacy_out.join("exact_matching_cids.md")).expect("read legacy md");
    assert_eq!(legacy_md.rows, exact_md.rows);

    // 4. repo_wide_exact_cid_audit (summary + detailed sections in Markdown)
    run_repo_wide_exact_audit(&cfg, &artifacts).expect("run_repo_wide_exact_audit");
    let repo_tsv =
        read_tsv_audit(&out.join("all_exact_matching_cids.tsv")).expect("read repo TSV");
    let repo_json =
        read_json_audit(&out.join("all_exact_matching_cids.json")).expect("read repo JSON");
    let repo_md_tables = read_markdown_audits(&out.join("all_exact_matching_cids_by_second_submitter.md"))
        .expect("read multi-section repo MD");
    assert_eq!(repo_tsv.rows.len(), 2);
    assert_eq!(repo_json.rows, repo_tsv.rows);
    assert_eq!(repo_md_tables.len(), 2);
    assert_eq!(
        repo_md_tables[0].report_kind,
        AuditReportKind::RepoWideSummary.as_str()
    );
    assert_eq!(
        repo_md_tables[1].report_kind,
        AuditReportKind::RepoWideExactMatches.as_str()
    );
    // faddat has 1 match >= 1000 bytes (Gamma.2, MERGED), 2 matches total, largest = Gamma.2 bytes, 1 merged >= 1000.
    let gamma_bytes = artifacts
        .iter()
        .find(|a| a.n == 105)
        .expect("PR 105")
        .data
        .len();
    assert!(gamma_bytes >= 1000);
    assert_eq!(
        repo_md_tables[0].rows,
        vec![vec![
            "faddat".to_owned(),
            "1".to_owned(),
            "2".to_owned(),
            gamma_bytes.to_string(),
            "1".to_owned(),
        ]]
    );
    assert_eq!(repo_md_tables[1].rows, repo_tsv.rows);

    // Compare against golden fixtures on disk.
    let golden_dir = fixtures_dir().join("golden");
    for name in [
        "matching_cids.tsv",
        "matching_cids_report.md",
        "matching_cids.json",
        "cross_pr_matching_cids.tsv",
        "exact_matching_cids.md",
        "all_exact_matching_cids.tsv",
        "all_exact_matching_cids_by_second_submitter.md",
    ] {
        let golden_path = golden_dir.join(name);
        let actual = fs::read_to_string(out.join(name)).expect("read generated output");
        let expected = fs::read_to_string(&golden_path)
            .unwrap_or_else(|e| panic!("missing golden fixture {}: {e}", golden_path.display()));
        assert_eq!(actual, expected, "golden mismatch for {name}");
    }
}

#[test]
fn jsonl_abbreviated_keys_and_relative_local_file_resolution() {
    let tmp = TempDir::new().expect("tempdir");
    let out = tmp.path().join("out");
    let jsonl_path = fixtures_dir().join("metadata.jsonl");
    let args = vec![
        "--input".to_owned(),
        jsonl_path.display().to_string(),
        "--out".to_owned(),
        out.display().to_string(),
    ];
    let count = run_binary("run_ipfs_cid_audit", &args).expect("run_binary jsonl");
    assert_eq!(count, Some(2));
    let matching = read_tsv_audit(&out.join("matching_cids.tsv")).expect("read matching tsv");
    assert_eq!(matching.rows.len(), 1);
    assert_eq!(matching.rows[0][0], "EXACT");
    assert_eq!(matching.rows[0][1], "jsonl-faddat");
    assert_eq!(matching.rows[0][4], "jsonl-alice");
}

#[test]
fn missing_files_and_invalid_inputs_return_explicit_errors() {
    let tmp = TempDir::new().expect("tempdir");
    let out = tmp.path().join("out");
    fs::create_dir_all(&out).expect("mkdir out");

    // 1. Missing metadata file.
    let missing_meta = Config {
        input: tmp.path().join("nonexistent.json"),
        out: out.clone(),
        exports: tmp.path().join("exports"),
        author: "faddat".to_owned(),
    };
    let err = load_artifacts(&missing_meta).expect_err("missing metadata must error");
    assert!(err.to_string().contains("nonexistent.json"));

    // 2. Missing exported artifact file for PR 201.
    let meta_missing_art = tmp.path().join("missing_art.json");
    fs::write(
        &meta_missing_art,
        r#"[{"number":201,"author":"faddat","createdAt":"2026-01-01T00:00:00Z","state":"OPEN","path":"proofs/Missing.1.lean"}]"#,
    )
    .expect("write meta");
    let err = load_artifacts(&Config {
        input: meta_missing_art,
        out: out.clone(),
        exports: tmp.path().join("empty_exports"),
        author: "faddat".to_owned(),
    })
    .expect_err("missing artifact file must error");
    assert!(err.to_string().contains("missing local artifact"));
    assert!(err.to_string().contains("PR 201"));

    // 3. Missing author.
    let meta_no_author = tmp.path().join("no_author.json");
    fs::write(
        &meta_no_author,
        r#"[{"number":202,"createdAt":"2026-01-01T00:00:00Z","state":"OPEN","path":"proofs/A.lean"}]"#,
    )
    .expect("write no_author");
    let err = load_artifacts(&Config {
        input: meta_no_author,
        out: out.clone(),
        exports: tmp.path().join("empty_exports"),
        author: "faddat".to_owned(),
    })
    .expect_err("missing author must error");
    assert!(err.to_string().contains("missing author"));

    // 4. Path traversal / invalid artifact path rejected.
    let meta_bad_path = tmp.path().join("bad_path.json");
    fs::write(
        &meta_bad_path,
        r#"[{"number":203,"author":"faddat","createdAt":"2026-01-01T00:00:00Z","state":"OPEN","path":"../secret.lean"}]"#,
    )
    .expect("write bad_path");
    let err = load_artifacts(&Config {
        input: meta_bad_path,
        out: out.clone(),
        exports: tmp.path().join("empty_exports"),
        author: "faddat".to_owned(),
    })
    .expect_err("invalid path must error");
    assert!(err.to_string().contains("invalid path"));

    // 5. Missing createdAt fails cross-PR and repo-wide audits.
    let exports_no_ts = tmp.path().join("exports_no_ts");
    fs::create_dir_all(exports_no_ts.join("204/proofs")).expect("mkdir");
    fs::write(exports_no_ts.join("204/proofs/NoTs.lean"), b"theorem x : True := trivial\n")
        .expect("write lean");
    let meta_no_ts = tmp.path().join("no_ts.json");
    fs::write(
        &meta_no_ts,
        r#"[{"number":204,"author":"faddat","state":"OPEN","path":"proofs/NoTs.lean"}]"#,
    )
    .expect("write meta_no_ts");
    let cfg_no_ts = Config {
        input: meta_no_ts,
        out: out.clone(),
        exports: exports_no_ts,
        author: "faddat".to_owned(),
    };
    let loaded = load_artifacts(&cfg_no_ts).expect("load without createdAt");
    assert!(run_cross_pr_audit(&cfg_no_ts, &loaded).is_err());
    assert!(run_repo_wide_exact_audit(&cfg_no_ts, &loaded).is_err());

    // 6. make_exact_md errors cleanly on missing columns and non-numeric fields.
    let bad_tsv_missing_col = tmp.path().join("bad_missing_col.tsv");
    fs::write(&bad_tsv_missing_col, "match_type\tbytes\nEXACT\t10\n").expect("write");
    assert!(run_make_exact_md(&Config {
        input: bad_tsv_missing_col,
        out: out.clone(),
        exports: tmp.path().to_path_buf(),
        author: "faddat".to_owned(),
    })
    .is_err());

    let bad_tsv_nan = tmp.path().join("bad_nan.tsv");
    fs::write(
        &bad_tsv_nan,
        "match_type\tbytes\tother_created\tother_pr\nEXACT\tnot_a_number\t2026-01-01T00:00:00Z\t1\n",
    )
    .expect("write");
    assert!(run_make_exact_md(&Config {
        input: bad_tsv_nan,
        out: out.clone(),
        exports: tmp.path().to_path_buf(),
        author: "faddat".to_owned(),
    })
    .is_err());

    // 7. CLI argument errors and unknown binary name.
    assert!(parse_config(&[]).is_err());
    assert!(parse_config(&["--input".to_owned()]).is_err());
    assert!(parse_config(&["--bogus".to_owned(), "1".to_owned()]).is_err());
    assert!(run_binary(
        "unknown_tool",
        &[
            "--input".to_owned(),
            fixtures_dir().join("metadata.jsonl").display().to_string(),
            "--out".to_owned(),
            out.display().to_string(),
        ],
    )
    .is_err());
}
