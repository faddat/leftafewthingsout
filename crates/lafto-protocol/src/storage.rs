//! Crash-safe atomic file persistence (`fsync` file + parent dir) and SHA-256 ledger verification.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically write `bytes` to `path` via a sibling temporary file, syncing both the
/// temporary file and the parent directory before returning.
pub fn atomic_write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!(
        "{}.tmp.{}.{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or("dat"),
        std::process::id(),
        seq
    ));
    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    sync_parent_dir(path)?;
    Ok(())
}

/// Append a single JSONL line to `path` and `sync_all` so power loss does not drop committed rows.
pub fn append_jsonl_synced(path: &Path, line: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(line.as_bytes())?;
    if !line.ends_with('\n') {
        f.write_all(b"\n")?;
    }
    f.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Canonical SHA-256 hash of a ledger entry object (matching `hub-rs` `prev_hash` chaining).
pub fn ledger_entry_hash(entry_without_hash: &Value) -> Result<String, serde_json::Error> {
    let encoded = serde_json::to_string(entry_without_hash)?;
    let mut h = Sha256::new();
    h.update(encoded.as_bytes());
    let digest = h.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainReport {
    pub rows: usize,
    pub head_hash: String,
}

/// Verify that every row in `public_ledger.jsonl` links `prev_hash` to the prior row's
/// `entry_hash` (starting from `"genesis"`), and that `entry_hash` is non-empty hex.
pub fn verify_ledger_chain(jsonl: &str) -> Result<ChainReport, String> {
    let mut expected_prev = "genesis".to_string();
    let mut rows = 0usize;
    for (idx, raw) in jsonl.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("ledger line {} invalid JSON: {e}", idx + 1))?;
        let prev = val
            .get("prev_hash")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ledger line {} missing prev_hash", idx + 1))?;
        let entry_hash = val
            .get("entry_hash")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("ledger line {} missing entry_hash", idx + 1))?;
        if prev != expected_prev {
            return Err(format!(
                "ledger line {} broken chain: expected prev_hash={expected_prev}, got {prev}",
                idx + 1
            ));
        }
        if entry_hash.len() != 64 || !entry_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "ledger line {} malformed entry_hash: {entry_hash}",
                idx + 1
            ));
        }
        expected_prev = entry_hash.to_string();
        rows += 1;
    }
    Ok(ChainReport {
        rows,
        head_hash: expected_prev,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::thread;

    fn unique_test_dir(label: &str) -> PathBuf {
        static DIR_SEQ: AtomicU64 = AtomicU64::new(0);
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("lafto-proto-{label}-{}-{n}", std::process::id()))
    }

    fn build_valid_chain_rows(count: usize) -> Vec<(String, String)> {
        let mut rows = Vec::with_capacity(count);
        let mut prev = "genesis".to_string();
        for seq in 1..=count {
            let body = json!({
                "seq": seq,
                "node_id": format!("pub_node_{seq}"),
                "fee_bps": 1000,
                "prev_hash": prev,
            });
            let entry_hash = ledger_entry_hash(&body).unwrap_or_else(|e| panic!("{e}"));
            let full = json!({
                "seq": seq,
                "node_id": format!("pub_node_{seq}"),
                "fee_bps": 1000,
                "prev_hash": prev,
                "entry_hash": entry_hash,
            });
            let line = serde_json::to_string(&full).unwrap_or_else(|e| panic!("{e}"));
            prev = entry_hash.clone();
            rows.push((line, entry_hash));
        }
        rows
    }

    #[test]
    fn atomic_write_and_append_round_trip() {
        let dir = unique_test_dir("roundtrip");
        let p = dir.join("state.json");
        atomic_write_synced(&p, b"{\"ok\":true}").unwrap_or_else(|e| panic!("{e}"));
        let got = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got, "{\"ok\":true}");

        let log = dir.join("events.jsonl");
        append_jsonl_synced(&log, "{\"seq\":1}").unwrap_or_else(|e| panic!("{e}"));
        append_jsonl_synced(&log, "{\"seq\":2}").unwrap_or_else(|e| panic!("{e}"));
        let lines = fs::read_to_string(&log).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(lines.lines().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_ledger_chain_accepts_valid_and_rejects_tampered() {
        let h1 = ledger_entry_hash(&json!({"seq":1,"prev_hash":"genesis"}))
            .unwrap_or_else(|e| panic!("{e}"));
        let h2 =
            ledger_entry_hash(&json!({"seq":2,"prev_hash":h1})).unwrap_or_else(|e| panic!("{e}"));
        let valid = format!(
            "{{\"seq\":1,\"prev_hash\":\"genesis\",\"entry_hash\":\"{h1}\"}}\n{{\"seq\":2,\"prev_hash\":\"{h1}\",\"entry_hash\":\"{h2}\"}}\n"
        );
        let report = verify_ledger_chain(&valid).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.rows, 2);
        assert_eq!(report.head_hash, h2);

        let broken = format!(
            "{{\"seq\":1,\"prev_hash\":\"genesis\",\"entry_hash\":\"{h1}\"}}\n{{\"seq\":2,\"prev_hash\":\"deadbeef\",\"entry_hash\":\"{h2}\"}}\n"
        );
        assert!(verify_ledger_chain(&broken).is_err());
    }

    #[test]
    fn crash_recovery_leftover_tmp_siblings_do_not_block_atomic_overwrite() {
        let dir = unique_test_dir("leftover-tmp");
        fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let target = dir.join("state.json");

        // Seed an initial valid file plus stale `.tmp.*` siblings left behind by simulated crashes.
        atomic_write_synced(&target, br#"{"version":1,"state":"initial"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        let stale_siblings = [
            dir.join("state.json.tmp.99999"),
            dir.join("state.json.tmp.0.0"),
            dir.join(format!("state.json.tmp.{}", std::process::id())),
            dir.join(format!("state.json.tmp.{}.999999", std::process::id())),
        ];
        for (idx, stale) in stale_siblings.iter().enumerate() {
            let garbage = format!("{{\"version\":{idx},\"truncated\":");
            fs::write(stale, garbage.as_bytes()).unwrap_or_else(|e| panic!("{e}"));
        }

        // Atomic overwrite must succeed cleanly despite pre-existing `.tmp.*` siblings.
        let replacement = br#"{"version":2,"state":"recovered","ok":true}"#;
        atomic_write_synced(&target, replacement).unwrap_or_else(|e| panic!("{e}"));
        let got = fs::read_to_string(&target).unwrap_or_else(|e| panic!("{e}"));
        let parsed: Value = serde_json::from_str(&got).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(parsed["version"], 2);
        assert_eq!(parsed["state"], "recovered");
        assert_eq!(parsed["ok"], true);

        // Subsequent atomic overwrite also succeeds and leaves no newly-created `.tmp.*` file behind.
        let before_entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("{e}")).count();
        atomic_write_synced(&target, br#"{"version":3,"state":"steady"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        let after_entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("{e}")).count();
        assert_eq!(before_entries, after_entries);
        let final_val: Value =
            serde_json::from_str(&fs::read_to_string(&target).unwrap_or_else(|e| panic!("{e}")))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(final_val["version"], 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_recovery_truncated_partial_trailing_jsonl_lines() {
        let dir = unique_test_dir("truncated-jsonl");
        let ledger_path = dir.join("public_ledger.jsonl");
        let rows = build_valid_chain_rows(4);

        for (line, _) in &rows[..3] {
            append_jsonl_synced(&ledger_path, line).unwrap_or_else(|e| panic!("{e}"));
        }
        let committed = fs::read_to_string(&ledger_path).unwrap_or_else(|e| panic!("{e}"));
        let baseline = verify_ledger_chain(&committed).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(baseline.rows, 3);
        assert_eq!(baseline.head_hash, rows[2].1);

        // Simulate power-loss truncation at every byte offset of a partial 4th line.
        let full_fourth = &rows[3].0;
        for cut in 1..full_fourth.len() {
            if !full_fourth.is_char_boundary(cut) {
                continue;
            }
            let partial = &full_fourth[..cut];
            let corrupted = format!("{committed}{partial}");
            let res = verify_ledger_chain(&corrupted);
            assert!(
                res.is_err(),
                "expected truncated trailing line at cut={cut} ({partial:?}) to fail verification"
            );
        }

        // Write a partial trailing line without newline directly to disk and verify detection + recovery.
        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&ledger_path)
                .unwrap_or_else(|e| panic!("{e}"));
            f.write_all(b"{\"seq\":4,\"prev_hash\":\"")
                .unwrap_or_else(|e| panic!("{e}"));
            f.sync_all().unwrap_or_else(|e| panic!("{e}"));
        }
        let on_disk = fs::read_to_string(&ledger_path).unwrap_or_else(|e| panic!("{e}"));
        let err = verify_ledger_chain(&on_disk)
            .err()
            .unwrap_or_else(|| panic!("truncated on-disk ledger must fail"));
        assert!(err.contains("line 4"), "unexpected error: {err}");
        assert!(err.contains("invalid JSON"), "unexpected error: {err}");

        // Recovering by stripping the incomplete trailing line restores the exact committed chain.
        let recovered: String = on_disk.lines().take(3).map(|l| format!("{l}\n")).collect();
        let report = verify_ledger_chain(&recovered).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report, baseline);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_recovery_tampered_hashes_and_invalid_json_at_start_middle_end() {
        let rows = build_valid_chain_rows(5);
        let lines: Vec<String> = rows.iter().map(|(l, _)| l.clone()).collect();
        let valid_jsonl = format!("{}\n", lines.join("\n"));
        let report = verify_ledger_chain(&valid_jsonl).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.rows, 5);
        assert_eq!(report.head_hash, rows[4].1);

        // Blank lines between valid entries are ignored without breaking the chain.
        let with_blanks = format!("\n{}\n\n   \n{}\n", lines[0], lines[1..].join("\n\n"));
        let blank_report = verify_ledger_chain(&with_blanks).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(blank_report, report);

        for target_idx in [0usize, 2usize, 4usize] {
            let expected_line_tag = format!("line {}", target_idx + 1);

            // 1. Tampered prev_hash at start / middle / end.
            let mut tampered_prev = lines.clone();
            let mut obj: Value =
                serde_json::from_str(&tampered_prev[target_idx]).unwrap_or_else(|e| panic!("{e}"));
            obj["prev_hash"] =
                json!("0000000000000000000000000000000000000000000000000000000000000000");
            tampered_prev[target_idx] =
                serde_json::to_string(&obj).unwrap_or_else(|e| panic!("{e}"));
            let err = verify_ledger_chain(&tampered_prev.join("\n"))
                .err()
                .unwrap_or_else(|| panic!("tampered prev_hash at idx {target_idx} must fail"));
            assert!(err.contains(&expected_line_tag), "got: {err}");
            assert!(err.contains("broken chain"), "got: {err}");

            // 2. Malformed entry_hash (wrong length and non-hex) at start / middle / end.
            for bad_hash in ["deadbeef", "", &"g".repeat(64), &"a".repeat(65)] {
                let mut tampered_eh = lines.clone();
                let mut obj: Value = serde_json::from_str(&tampered_eh[target_idx])
                    .unwrap_or_else(|e| panic!("{e}"));
                obj["entry_hash"] = json!(bad_hash);
                tampered_eh[target_idx] =
                    serde_json::to_string(&obj).unwrap_or_else(|e| panic!("{e}"));
                let err = verify_ledger_chain(&tampered_eh.join("\n"))
                    .err()
                    .unwrap_or_else(|| {
                        panic!("malformed entry_hash {bad_hash:?} at idx {target_idx} must fail")
                    });
                assert!(err.contains(&expected_line_tag), "got: {err}");
                assert!(err.contains("malformed entry_hash"), "got: {err}");
            }

            // 3. Valid-format 64-hex tampered entry_hash at start/middle breaks next row's prev_hash.
            if target_idx + 1 < lines.len() {
                let mut flipped_eh = lines.clone();
                let mut obj: Value =
                    serde_json::from_str(&flipped_eh[target_idx]).unwrap_or_else(|e| panic!("{e}"));
                let flipped = if rows[target_idx].1.starts_with('0') {
                    format!("1{}", &rows[target_idx].1[1..])
                } else {
                    format!("0{}", &rows[target_idx].1[1..])
                };
                obj["entry_hash"] = json!(flipped);
                flipped_eh[target_idx] =
                    serde_json::to_string(&obj).unwrap_or_else(|e| panic!("{e}"));
                let err = verify_ledger_chain(&flipped_eh.join("\n"))
                    .err()
                    .unwrap_or_else(|| panic!("flipped entry_hash at idx {target_idx} must fail"));
                let next_line_tag = format!("line {}", target_idx + 2);
                assert!(err.contains(&next_line_tag), "got: {err}");
                assert!(err.contains("broken chain"), "got: {err}");
            }

            // 4. Invalid JSON line at start / middle / end.
            for bad_json in ["{not-valid-json", "{\"seq\":1", "]["] {
                let mut bad_lines = lines.clone();
                bad_lines[target_idx] = bad_json.to_string();
                let err = verify_ledger_chain(&bad_lines.join("\n"))
                    .err()
                    .unwrap_or_else(|| {
                        panic!("invalid JSON {bad_json:?} at idx {target_idx} must fail")
                    });
                assert!(err.contains(&expected_line_tag), "got: {err}");
                assert!(err.contains("invalid JSON"), "got: {err}");
            }

            // 5. Missing required fields at start / middle / end.
            let mut missing_prev = lines.clone();
            missing_prev[target_idx] = format!("{{\"entry_hash\":\"{}\"}}", rows[target_idx].1);
            let err = verify_ledger_chain(&missing_prev.join("\n"))
                .err()
                .unwrap_or_else(|| panic!("missing prev_hash at idx {target_idx} must fail"));
            assert!(err.contains(&expected_line_tag), "got: {err}");
            assert!(err.contains("missing prev_hash"), "got: {err}");

            let mut missing_eh = lines.clone();
            let prev_for_idx = if target_idx == 0 {
                "genesis"
            } else {
                rows[target_idx - 1].1.as_str()
            };
            missing_eh[target_idx] = format!("{{\"prev_hash\":\"{prev_for_idx}\"}}");
            let err = verify_ledger_chain(&missing_eh.join("\n"))
                .err()
                .unwrap_or_else(|| panic!("missing entry_hash at idx {target_idx} must fail"));
            assert!(err.contains(&expected_line_tag), "got: {err}");
            assert!(err.contains("missing entry_hash"), "got: {err}");
        }
    }

    #[test]
    fn concurrent_atomic_write_synced_always_produces_valid_json() {
        let dir = unique_test_dir("concurrent-atomic");
        let target = dir.join("shared_state.json");
        atomic_write_synced(
            &target,
            br#"{"writer":0,"iter":0,"pad":"seed","pad_len":4}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let done = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..2 {
            let path = target.clone();
            let done_flag = Arc::clone(&done);
            readers.push(thread::spawn(move || {
                let mut observed = 0usize;
                while !done_flag.load(Ordering::Acquire) {
                    if let Ok(raw) = fs::read_to_string(&path) {
                        let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
                            panic!("reader observed half-written/invalid JSON ({e}): {raw:?}")
                        });
                        let pad = parsed["pad"]
                            .as_str()
                            .unwrap_or_else(|| panic!("missing pad string in {parsed}"));
                        let pad_len = parsed["pad_len"]
                            .as_u64()
                            .unwrap_or_else(|| panic!("missing pad_len in {parsed}"));
                        assert_eq!(pad.len() as u64, pad_len);
                        observed += 1;
                    }
                    thread::yield_now();
                }
                observed
            }));
        }

        let mut writers = Vec::new();
        for writer_id in 1usize..=6 {
            let path = target.clone();
            writers.push(thread::spawn(move || {
                for iter in 0usize..25 {
                    let pad_len = 32 + ((writer_id * 131 + iter * 57) % 4096);
                    let ch = char::from(b'a' + ((writer_id + iter) % 26) as u8);
                    let pad: String = std::iter::repeat_n(ch, pad_len).collect();
                    let payload = json!({
                        "writer": writer_id,
                        "iter": iter,
                        "pad": pad,
                        "pad_len": pad_len,
                    });
                    let bytes = serde_json::to_vec(&payload).unwrap_or_else(|e| panic!("{e}"));
                    atomic_write_synced(&path, &bytes)
                        .unwrap_or_else(|e| panic!("writer {writer_id} iter {iter} failed: {e}"));
                }
            }));
        }

        for w in writers {
            w.join()
                .unwrap_or_else(|_| panic!("writer thread panicked"));
        }
        done.store(true, Ordering::Release);
        for r in readers {
            let _ = r
                .join()
                .unwrap_or_else(|_| panic!("reader thread panicked"));
        }

        // Verify final file on disk is complete valid JSON and no leftover `.tmp.*` siblings exist.
        let final_raw = fs::read_to_string(&target).unwrap_or_else(|e| panic!("{e}"));
        let final_val: Value = serde_json::from_str(&final_raw)
            .unwrap_or_else(|e| panic!("final file invalid JSON ({e}): {final_raw:?}"));
        let pad = final_val["pad"]
            .as_str()
            .unwrap_or_else(|| panic!("missing final pad"));
        let pad_len = final_val["pad_len"]
            .as_u64()
            .unwrap_or_else(|| panic!("missing final pad_len"));
        assert_eq!(pad.len() as u64, pad_len);

        let leftover_tmps: Vec<String> = fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{e}"))
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "unexpected leftover tmp files: {leftover_tmps:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_real_repo_sample_ledger_fixture() {
        let fixture_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sample_ledger.jsonl");
        let raw = fs::read_to_string(&fixture_path)
            .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", fixture_path.display()));
        let report = verify_ledger_chain(&raw)
            .unwrap_or_else(|e| panic!("fixture failed chain verification: {e}"));
        assert_eq!(report.rows, 1);
        assert_eq!(
            report.head_hash,
            "3b419f70e3f23c3c9cc2c0d39be222234be31f3a6bc9d3a36a5b6fd3600b0c11"
        );

        // Confirm fixture fee invariants and that tampering with the fixture is caught.
        let first_line = raw
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_else(|| panic!("fixture has no lines"));
        let row: Value = serde_json::from_str(first_line).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(row["fee_bps"], 1000);
        assert_eq!(row["prev_hash"], "genesis");

        let tampered = raw.replace("\"genesis\"", "\"tampered\"");
        assert!(verify_ledger_chain(&tampered).is_err());
        let truncated = &first_line[..first_line.len() / 2];
        assert!(verify_ledger_chain(truncated).is_err());
    }
}
