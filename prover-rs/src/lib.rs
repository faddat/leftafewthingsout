#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod events;
pub mod lint;
pub mod toolchain;

pub use events::ProverEvent;

use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Confirm the exact submitted bytes against the receipt helper's durable ledger.
pub fn confirmed_receipt(target: &str, file: &Path) -> Option<(Option<u64>, String)> {
    let root = std::env::var_os("LTS_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .map(Path::to_owned)
        })?;
    let dir = std::env::var_os("LTS_RECEIPTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("lts_receipts"));
    let hash: String = Sha256::digest(fs::read(file).ok()?)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let text = fs::read_to_string(dir.join("receipts.tsv")).ok()?;
    text.lines().rev().find_map(|line| {
        let c: Vec<_> = line.split('\t').collect();
        if c.len() >= 8
            && c[4] == target
            && c[5] == hash
            && [
                "receipt",
                "already_received",
                "identical_to_an_earlier_receipt",
            ]
            .contains(&c[6])
        {
            Some((c[7].parse().ok(), line.to_owned()))
        } else {
            None
        }
    })
}
