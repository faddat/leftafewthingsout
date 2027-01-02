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
