use lafto_sweep::{log, parent_dir, timestamp};
use regex::Regex;
use std::{
    collections::{BTreeSet, HashSet},
    error::Error,
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
const TACTIC: &str = "first | decide | omega | norm_num | ring | linarith | nlinarith | positivity | tauto | simp_all | (intros; omega) | (intros; norm_num) | (intros; linarith) | (intros; ring) | (intros; positivity) | aesop | grind";

#[derive(Clone)]
struct Item {
    id: String,
    source: String,
}
struct Options {
    lean_env: Option<Vec<(OsString, OsString)>>,
    fc: PathBuf,
    statements: PathBuf,
    queue: PathBuf,
    scratch: PathBuf,
    solved: PathBuf,
    log: PathBuf,
    workers: usize,
    start: usize,
    end: usize,
    batch: usize,
    max_lines: usize,
}

fn options() -> Result<Option<Options>> {
    let mut o = Options {
        lean_env: None,
        fc: PathBuf::new(),
        statements: PathBuf::new(),
        queue: PathBuf::new(),
        scratch: "/tmp/oma_sweep".into(),
        solved: "/tmp/zero_token_solved".into(),
        log: "/tmp/zero_token_sweep.log".into(),
        workers: 2,
        start: 0,
        end: 0,
        batch: 12,
        max_lines: 45,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("zero-token-lean-sweeper --fc-dir DIR --stmts-dir DIR --queue JSONL [--workers 2] [--batch-size 12] [--max-lines 45] [--start-idx 0] [--end-idx 0] [--shm-dir DIR] [--solved-dir DIR] [--log FILE]");
            return Ok(None);
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--fc-dir" => o.fc = value.into(),
            "--stmts-dir" => o.statements = value.into(),
            "--queue" => o.queue = value.into(),
            "--shm-dir" => o.scratch = value.into(),
            "--solved-dir" => o.solved = value.into(),
            "--log" => o.log = value.into(),
            "--workers" => o.workers = value.parse()?,
            "--start-idx" => o.start = value.parse()?,
            "--end-idx" => o.end = value.parse()?,
            "--batch-size" => o.batch = value.parse()?,
            "--max-lines" => o.max_lines = value.parse()?,
            _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    if o.fc.as_os_str().is_empty()
        || o.statements.as_os_str().is_empty()
        || o.queue.as_os_str().is_empty()
    {
        return Err("--fc-dir, --stmts-dir, and --queue are required".into());
    }
    if o.workers == 0 || o.workers > 256 || o.batch == 0 {
        return Err("workers must be 1..=256 and batch size positive".into());
    }
    if o.end != 0 && o.end < o.start {
        return Err("end index precedes start index".into());
    }
    o.fc = fs::canonicalize(&o.fc)?;
    fs::create_dir_all(&o.scratch)?;
    o.scratch = fs::canonicalize(&o.scratch)?;
    fs::create_dir_all(&o.solved)?;
    parent_dir(&o.log)?;
    Ok(Some(o))
}

fn replace(source: &str) -> Option<String> {
    let idx = source.find("theorem main")?;
    static FORBIDDEN: OnceLock<Regex> = OnceLock::new();
    let forbidden = FORBIDDEN
        .get_or_init(|| Regex::new(r"\b(sorry|admit|axiom|sorryAx|native_decide)\b").unwrap());
    if forbidden.is_match(&source[..idx]) {
        return None;
    }
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| Regex::new(r":=\s*(?:by\s+)?sorry\b").unwrap());
    if !pattern.is_match(&source[idx..]) {
        return None;
    }
    let tail = pattern.replace(&source[idx..], format!(":= by\n  {TACTIC}").as_str());
    let output = format!("{}{tail}", &source[..idx]);
    if forbidden.is_match(&output) {
        return None;
    }
    Some(output)
}

// Capture Lake's complete child environment once; never print its values.
// Direct Lean then keeps the exact project/toolchain environment without paying
// Lake startup for every batch and standalone verification. Fall back on error.
#[cfg(unix)]
fn bounded_environment_output(command: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    use std::{io::Read, os::unix::process::CommandExt, sync::mpsc};
    const MAX_ENV_BYTES: usize = 1024 * 1024;
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.by_ref().take(MAX_ENV_BYTES as u64 + 1).read_to_end(&mut bytes)
            .ok().filter(|_| bytes.len() <= MAX_ENV_BYTES).map(|_| bytes);
        let _ = send.send(result);
    });
    let deadline = Instant::now() + timeout;
    let result = (|| {
        loop {
            if let Some(status) = child.try_wait().ok()? {
                if !status.success() { return None; }
                // Bound a pipe held open by a descendant after Lake exits, too.
                return receive.recv_timeout(deadline.checked_duration_since(Instant::now())?).ok()?;
            }
            if Instant::now() >= deadline { return None; }
            thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_none() {
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL); }
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn lean_environment(fc: &Path) -> Option<Vec<(OsString, OsString)>> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let output = bounded_environment_output(
            Command::new("lake").args(["env", "env", "-0"]).current_dir(fc),
            Duration::from_secs(30),
        )?;
        let mut vars = Vec::new();
        for field in output.split(|&b| b == 0).filter(|f| !f.is_empty()) {
            let eq = field.iter().position(|&b| b == b'=')?;
            if eq == 0 {
                return None;
            }
            vars.push((
                OsString::from_vec(field[..eq].to_vec()),
                OsString::from_vec(field[eq + 1..].to_vec()),
            ));
        }
        if !vars.iter().any(|(k, _)| k == "PATH") {
            return None;
        }
        Some(vars)
    }
    #[cfg(not(unix))]
    {
        let _ = fc;
        None
    }
}

struct LeanOutput {
    success: bool,
    timed_out: bool,
    text: String,
}
fn spawn_with_fallback(
    command: &mut Command,
    fallback: impl FnOnce() -> std::io::Result<Command>,
) -> std::io::Result<std::process::Child> {
    match command.spawn() {
        Ok(child) => Ok(child),
        Err(_) => fallback()?.spawn(),
    }
}

fn configure_lean_command(
    mut command: Command,
    o: &Options,
    source: &Path,
    stdout_path: &Path,
    stderr_path: &Path,
) -> std::io::Result<Command> {
    command
        .arg(source)
        .current_dir(&o.fc)
        .stdin(Stdio::null())
        .stdout(File::create(stdout_path)?)
        .stderr(File::create(stderr_path)?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    Ok(command)
}

fn lean(o: &Options, source: &Path, timeout: u64) -> Result<LeanOutput> {
    let stdout_path = source.with_extension("stdout");
    let stderr_path = source.with_extension("stderr");
    let command = if let Some(env) = &o.lean_env {
        let mut command = Command::new("lean");
        command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
        command
    } else {
        let mut command = Command::new("lake");
        command.args(["env", "lean"]);
        command
    };
    let mut command = configure_lean_command(command, o, source, &stdout_path, &stderr_path)?;
    // Retry only failure to spawn direct Lean. A launched verifier's exit code
    // and timeout always flow to the original result handling without a retry.
    let mut child = if o.lean_env.is_some() {
        spawn_with_fallback(&mut command, || {
            let mut fallback = Command::new("lake");
            fallback.args(["env", "lean"]);
            configure_lean_command(fallback, o, source, &stdout_path, &stderr_path)
        })?
    } else {
        command.spawn()?
    };
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(timeout) {
            timed_out = true;
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.kill();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let text = format!(
        "{}\n{}",
        fs::read_to_string(&stdout_path)?,
        fs::read_to_string(&stderr_path)?
    );
    let _ = fs::remove_file(stdout_path);
    let _ = fs::remove_file(stderr_path);
    Ok(LeanOutput {
        success: status.success(),
        timed_out,
        text,
    })
}

fn batch(o: &Options, worker: usize, items: &[Item]) -> Result<usize> {
    let started = Instant::now();
    let mut imports = BTreeSet::from(["import Mathlib".to_string()]);
    let mut bodies = Vec::new();
    for item in items {
        let transformed = &item.source;
        let mut body = Vec::new();
        for line in transformed.lines() {
            if line.trim().starts_with("import ") {
                imports.insert(line.trim().to_string());
            } else {
                body.push(line);
            }
        }
        bodies.push(body.join("\n"));
    }
    let mut src = imports.into_iter().collect::<Vec<_>>().join("\n");
    src.push_str(
        "\nset_option linter.unusedVariables false\nset_option linter.unusedTactic false\n",
    );
    let mut ranges = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        let start = src.lines().count() + 1;
        src.push_str(&format!(
            "namespace Sweep_{i}\nset_option maxHeartbeats 80000\n{body}\nend Sweep_{i}\n"
        ));
        ranges.push((start, src.lines().count()));
    }
    let tmp = o
        .scratch
        .join(format!("sweep_w{worker}_{}.lean", std::process::id()));
    fs::write(&tmp, &src)?;
    let outcome = lean(o, &tmp, 180);
    let _ = fs::remove_file(&tmp);
    let outcome = outcome?;
    let mut errored = HashSet::new();
    static ERRORS: OnceLock<Regex> = OnceLock::new();
    let errors = ERRORS.get_or_init(|| Regex::new(r":(\d+):\d+:\s*error:").unwrap());
    let mut global_error = outcome.timed_out;
    for capture in errors.captures_iter(&outcome.text) {
        let line: usize = capture[1].parse()?;
        match ranges
            .iter()
            .position(|&(start, end)| start <= line && line <= end)
        {
            Some(i) => {
                errored.insert(i);
            }
            None => global_error = true,
        }
    }
    if !outcome.success && errored.is_empty() {
        global_error = true;
    }
    let mut winners = Vec::new();
    if !global_error {
        for (i, item) in items.iter().enumerate() {
            if errored.contains(&i) {
                continue;
            }
            let standalone = format!("{}\n", item.source);
            let verify = o.scratch.join(format!(
                "verify_w{worker}_{}_{}.lean",
                std::process::id(),
                i
            ));
            fs::write(&verify, &standalone)?;
            let checked = lean(o, &verify, 90);
            let _ = fs::remove_file(&verify);
            let checked = checked?;
            if checked.success
                && !checked.timed_out
                && !checked.text.contains("declaration uses 'sorry'")
            {
                let output = o.solved.join(format!("{}.lean", item.id));
                fs::write(&output, standalone)?;
                winners.push(item.id.clone());
                log(&o.log, &format!("ZERO_TOKEN_CANDIDATE | ts={} | id={} | file={} | validation=standalone_lean | needs=tools/check.sh", timestamp(), item.id, output.display()))?;
            }
        }
    }
    log(&o.log, &format!("SWEEP_BATCH | w={worker} | tested={} | candidates={} | sec={:.1} | winners={winners:?}", items.len(), winners.len(), started.elapsed().as_secs_f64()))?;
    Ok(winners.len())
}

fn main() -> Result<()> {
    let Some(mut o) = options()? else {
        return Ok(());
    };
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for line in fs::read_to_string(&o.queue)?
        .lines()
        .filter(|s| !s.trim().is_empty())
    {
        let row: serde_json::Value = serde_json::from_str(line)?;
        let id = row["id"].as_str().ok_or("queue row lacks string id")?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .".contains(&b))
            || id == "."
            || id == ".."
        {
            return Err(format!("unsafe statement id: {id:?}").into());
        }
        if !seen.insert(id.to_string()) || o.solved.join(format!("{id}.lean")).exists() {
            continue;
        }
        let path = o.statements.join(format!("{id}.lean"));
        if !path.is_file() {
            continue;
        }
        let source = fs::read_to_string(path)?;
        let count = source
            .lines()
            .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("--"))
            .count();
        if count <= o.max_lines {
            if let Some(source) = replace(&source) {
                items.push(Item {
                    id: id.into(),
                    source,
                });
            }
        }
    }
    let end = if o.end == 0 {
        items.len()
    } else {
        o.end.min(items.len())
    };
    let items = &items[o.start.min(end)..end];
    log(
        &o.log,
        &format!(
            "ZERO_TOKEN_SWEEPER_START | ts={} | fc_dir={} | workers={} | candidates={} | batch={}",
            timestamp(),
            o.fc.display(),
            o.workers,
            items.len(),
            o.batch
        ),
    )?;
    if !items.is_empty() {
        o.lean_env = lean_environment(&o.fc);
    }
    let batches: Vec<_> = items.chunks(o.batch).collect();
    let next = AtomicUsize::new(0);
    let total = thread::scope(|scope| -> Result<usize> {
        let handles: Vec<_> = (0..o.workers)
            .map(|worker| {
                let (o, batches, next) = (&o, &batches, &next);
                scope.spawn(move || -> Result<usize> {
                    let mut total = 0;
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(items) = batches.get(i) else {
                            return Ok(total);
                        };
                        total += batch(o, worker, items)?;
                    }
                })
            })
            .collect();
        let mut total = 0;
        for handle in handles {
            total += handle.join().map_err(|_| "sweeper worker panicked")??;
        }
        Ok(total)
    })?;
    log(
        &o.log,
        &format!(
            "ZERO_TOKEN_SWEEPER_DONE | ts={} | total_candidates={total}",
            timestamp()
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn direct_spawn_failure_falls_back_but_verification_failure_does_not() {
        let retried = std::cell::Cell::new(false);
        let mut missing = Command::new(format!("/missing-lean-fixture-{}/lean", std::process::id()));
        let mut child = spawn_with_fallback(&mut missing, || {
            retried.set(true);
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "exit 0"]);
            Ok(command)
        }).expect("fallback process should spawn");
        assert!(child.wait().unwrap().success());
        assert!(retried.get());

        retried.set(false);
        let mut verifier = Command::new("/bin/sh");
        verifier.args(["-c", "exit 7"]);
        let mut child = spawn_with_fallback(&mut verifier, || {
            retried.set(true);
            Ok(Command::new("/bin/true"))
        }).expect("direct verifier should spawn");
        assert_eq!(child.wait().unwrap().code(), Some(7));
        assert!(!retried.get(), "verification failure must not trigger fallback");
    }

    #[test]
    fn cached_transform_is_stable_and_preserves_statement() {
        let source = "import Mathlib\ntheorem main (n : Nat) : n = n := by sorry\n";
        let expected = format!("import Mathlib\ntheorem main (n : Nat) : n = n := by\n  {TACTIC}\n");
        for _ in 0..8 { assert_eq!(replace(source).as_deref(), Some(expected.as_str())); }
        assert!(replace(&expected).is_none());
        for forbidden in ["axiom bad : False\n", "-- sorryAx\n", "-- native_decide\n"] {
            assert!(replace(&format!("{forbidden}{source}")).is_none());
        }
        assert!(replace("theorem main : True := by sorry\n theorem leftover : True := by sorry").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn environment_capture_is_bounded_and_preserves_nul_bytes() {
        let bytes = bounded_environment_output(
            Command::new("/bin/sh").args(["-c", "printf 'PATH=/fixture\\000LEAN_PATH=a=b\\000'"]),
            Duration::from_secs(2),
        ).expect("fixture environment capture");
        assert_eq!(bytes, b"PATH=/fixture\0LEAN_PATH=a=b\0");
        let started = Instant::now();
        assert!(bounded_environment_output(
            Command::new("/bin/sh").args(["-c", "sleep 5 & wait"]),
            Duration::from_millis(100),
        ).is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
