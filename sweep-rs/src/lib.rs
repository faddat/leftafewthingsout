#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::{fs::OpenOptions, io::{self, Write}, path::Path, time::{SystemTime, UNIX_EPOCH}};

pub fn timestamp() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn log(path: &Path, message: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{message}")
}

pub fn parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("lafto-sweep-lib-{}-{seq}-{tag}", std::process::id()))
    }

    #[test]
    fn timestamp_is_plausible_and_non_decreasing() {
        let t1 = timestamp();
        let t2 = timestamp();
        // 2020-01-01T00:00:00Z
        assert!(t1 >= 1_577_836_800, "unexpected timestamp {t1}");
        assert!(t2 >= t1);
    }

    #[test]
    fn parent_dir_handles_empty_bare_and_nested_paths() {
        assert!(parent_dir(Path::new("")).is_ok());
        assert!(parent_dir(Path::new("relative_only.log")).is_ok());

        let root = temp_root("nested");
        let target = root.join("a").join("b").join("c.log");
        assert!(parent_dir(&target).is_ok());
        assert!(root.join("a").join("b").is_dir());
        assert!(!target.exists());
        // Calling again when directories already exist is idempotent.
        assert!(parent_dir(&target).is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn log_creates_appends_and_rejects_invalid_targets() {
        let root = temp_root("log");
        let file = root.join("nested").join("events.log");
        // Missing parent directory fails cleanly.
        assert!(log(&file, "before parent").is_err());

        assert!(parent_dir(&file).is_ok());
        assert!(log(&file, "first line").is_ok());
        assert!(log(&file, "").is_ok());
        assert!(log(&file, "utf8: ∀ n ∈ ℕ").is_ok());

        let contents = fs::read_to_string(&file).expect("log file should be readable");
        assert_eq!(contents, "first line\n\nutf8: ∀ n ∈ ℕ\n");

        // Logging to a directory path fails cleanly.
        assert!(log(&root, "cannot write to dir").is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
