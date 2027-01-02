use std::{fs, process::Command};

#[test]
fn snapshot_respects_the_runtime_lock_and_starts_idle() {
    let path = std::env::temp_dir().join(format!("lts-tui-test-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let snapshot = || {
        Command::new(env!("CARGO_BIN_EXE_lts-tui"))
            .args(["--snapshot", "--data-dir"])
            .arg(&path)
            .output()
            .unwrap()
    };
    let lock = fs::File::create(path.join("runtime.lock")).unwrap();
    lock.try_lock().unwrap();
    let busy = snapshot();
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("Cannot lock profile"));
    drop(lock);
    let idle = snapshot();
    assert!(idle.status.success(), "{:?}", idle.stderr);
    let status: serde_json::Value = serde_json::from_slice(&idle.stdout).unwrap();
    assert_eq!(status["running"], false);
    assert_eq!(status["mesh_online"], false);
    assert_eq!(status["accounts"], serde_json::json!([]));
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn free_mode_rejects_conflicting_flags_and_empty_accounts() {
    use std::{io::Write, process::Stdio};
    let path = std::env::temp_dir().join(format!("lts-free-test-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_lts-tui"))
        .arg("--data-dir")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"start llm --allow-spend --free-only\nstart llm --free-only\nquit\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    fs::remove_dir_all(path).unwrap();
    assert!(result.status.success());
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("without --allow-spend"));
    assert!(out.contains("Free start rejected"));
    assert!(!out.contains("Start requested"));
}
