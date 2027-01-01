use lafto_sweep::{log, parent_dir, timestamp};
use regex::Regex;
use std::{collections::{BTreeSet, HashSet}, error::Error, fs::{self, File}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::atomic::{AtomicUsize, Ordering}, thread, time::{Duration, Instant}};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
const TACTIC: &str = "first | decide | omega | norm_num | ring | linarith | nlinarith | positivity | tauto | simp_all | (intros; omega) | (intros; norm_num) | (intros; linarith) | (intros; ring) | (intros; positivity) | aesop | grind";

#[derive(Clone)]
struct Item { id: String, source: String }
struct Options {
    fc: PathBuf, statements: PathBuf, queue: PathBuf, scratch: PathBuf, solved: PathBuf,
    log: PathBuf, workers: usize, start: usize, end: usize, batch: usize, max_lines: usize,
}

fn options() -> Result<Option<Options>> {
    let mut o = Options { fc: PathBuf::new(), statements: PathBuf::new(), queue: PathBuf::new(),
        scratch: "/tmp/oma_sweep".into(), solved: "/tmp/zero_token_solved".into(),
        log: "/tmp/zero_token_sweep.log".into(), workers: 2, start: 0, end: 0, batch: 12, max_lines: 45 };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("zero-token-lean-sweeper --fc-dir DIR --stmts-dir DIR --queue JSONL [--workers 2] [--batch-size 12] [--max-lines 45] [--start-idx 0] [--end-idx 0] [--shm-dir DIR] [--solved-dir DIR] [--log FILE]");
            return Ok(None);
        }
        let value = args.next().ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--fc-dir" => o.fc = value.into(), "--stmts-dir" => o.statements = value.into(),
            "--queue" => o.queue = value.into(), "--shm-dir" => o.scratch = value.into(),
            "--solved-dir" => o.solved = value.into(), "--log" => o.log = value.into(),
            "--workers" => o.workers = value.parse()?, "--start-idx" => o.start = value.parse()?,
            "--end-idx" => o.end = value.parse()?, "--batch-size" => o.batch = value.parse()?,
            "--max-lines" => o.max_lines = value.parse()?, _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    if o.fc.as_os_str().is_empty() || o.statements.as_os_str().is_empty() || o.queue.as_os_str().is_empty() {
        return Err("--fc-dir, --stmts-dir, and --queue are required".into());
    }
    if o.workers == 0 || o.workers > 256 || o.batch == 0 { return Err("workers must be 1..=256 and batch size positive".into()); }
    if o.end != 0 && o.end < o.start { return Err("end index precedes start index".into()); }
    o.fc = fs::canonicalize(&o.fc)?;
    fs::create_dir_all(&o.scratch)?;
    o.scratch = fs::canonicalize(&o.scratch)?;
    fs::create_dir_all(&o.solved)?;
    parent_dir(&o.log)?;
    Ok(Some(o))
}

fn replace(source: &str) -> Option<String> {
    let idx = source.find("theorem main")?;
    let forbidden = Regex::new(r"\b(sorry|admit|axiom|sorryAx|native_decide)\b").unwrap();
    if forbidden.is_match(&source[..idx]) { return None; }
    let pattern = Regex::new(r":=\s*(?:by\s+)?sorry\b").unwrap();
    if !pattern.is_match(&source[idx..]) { return None; }
    let tail = pattern.replace(&source[idx..], format!(":= by\n  {TACTIC}").as_str());
    let output = format!("{}{tail}", &source[..idx]);
    if forbidden.is_match(&output) { return None; }
    Some(output)
}

struct LeanOutput { success: bool, timed_out: bool, text: String }
fn lean(o: &Options, source: &Path, timeout: u64) -> Result<LeanOutput> {
    let stdout_path = source.with_extension("stdout");
    let stderr_path = source.with_extension("stderr");
    let mut command = Command::new("lake");
    command.args(["env", "lean"]).arg(source).current_dir(&o.fc)
        .stdin(Stdio::null()).stdout(File::create(&stdout_path)?).stderr(File::create(&stderr_path)?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? { break status; }
        if start.elapsed() >= Duration::from_secs(timeout) {
            timed_out = true;
            #[cfg(unix)]
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL); }
            let _ = child.kill();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(50));
    };
    let text = format!("{}\n{}", fs::read_to_string(&stdout_path)?, fs::read_to_string(&stderr_path)?);
    let _ = fs::remove_file(stdout_path);
    let _ = fs::remove_file(stderr_path);
    Ok(LeanOutput { success: status.success(), timed_out, text })
}

fn batch(o: &Options, worker: usize, items: &[Item]) -> Result<usize> {
    let started = Instant::now();
    let mut imports = BTreeSet::from(["import Mathlib".to_string()]);
    let mut bodies = Vec::new();
    for item in items {
        let transformed = replace(&item.source).ok_or("candidate changed during parsing")?;
        let mut body = Vec::new();
        for line in transformed.lines() {
            if line.trim().starts_with("import ") { imports.insert(line.trim().to_string()); }
            else { body.push(line); }
        }
        bodies.push(body.join("\n"));
    }
    let mut src = imports.into_iter().collect::<Vec<_>>().join("\n");
    src.push_str("\nset_option linter.unusedVariables false\nset_option linter.unusedTactic false\n");
    let mut ranges = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        let start = src.lines().count() + 1;
        src.push_str(&format!("namespace Sweep_{i}\nset_option maxHeartbeats 80000\n{body}\nend Sweep_{i}\n"));
        ranges.push((start, src.lines().count()));
    }
    let tmp = o.scratch.join(format!("sweep_w{worker}_{}.lean", std::process::id()));
    fs::write(&tmp, &src)?;
    let outcome = lean(o, &tmp, 180);
    let _ = fs::remove_file(&tmp);
    let outcome = outcome?;
    let mut errored = HashSet::new();
    let errors = Regex::new(r":(\d+):\d+:\s*error:")?;
    let mut global_error = outcome.timed_out;
    for capture in errors.captures_iter(&outcome.text) {
        let line: usize = capture[1].parse()?;
        match ranges.iter().position(|&(start, end)| start <= line && line <= end) {
            Some(i) => { errored.insert(i); }, None => global_error = true,
        }
    }
    if !outcome.success && errored.is_empty() { global_error = true; }
    let mut winners = Vec::new();
    if !global_error {
        for (i, item) in items.iter().enumerate() {
            if errored.contains(&i) { continue; }
            let standalone = format!("{}\n", replace(&item.source).ok_or("invalid candidate")?);
            let verify = o.scratch.join(format!("verify_w{worker}_{}_{}.lean", std::process::id(), i));
            fs::write(&verify, &standalone)?;
            let checked = lean(o, &verify, 90);
            let _ = fs::remove_file(&verify);
            let checked = checked?;
            if checked.success && !checked.timed_out && !checked.text.contains("declaration uses 'sorry'") {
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
    let Some(o) = options()? else { return Ok(()); };
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for line in fs::read_to_string(&o.queue)?.lines().filter(|s| !s.trim().is_empty()) {
        let row: serde_json::Value = serde_json::from_str(line)?;
        let id = row["id"].as_str().ok_or("queue row lacks string id")?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_- .".contains(&b)) || id == "." || id == ".." {
            return Err(format!("unsafe statement id: {id:?}").into());
        }
        if !seen.insert(id.to_string()) || o.solved.join(format!("{id}.lean")).exists() { continue; }
        let path = o.statements.join(format!("{id}.lean"));
        if !path.is_file() { continue; }
        let source = fs::read_to_string(path)?;
        let count = source.lines().filter(|s| !s.trim().is_empty() && !s.trim().starts_with("--")).count();
        if count <= o.max_lines && replace(&source).is_some() { items.push(Item { id: id.into(), source }); }
    }
    let end = if o.end == 0 { items.len() } else { o.end.min(items.len()) };
    let items = &items[o.start.min(end)..end];
    log(&o.log, &format!("ZERO_TOKEN_SWEEPER_START | ts={} | fc_dir={} | workers={} | candidates={} | batch={}", timestamp(), o.fc.display(), o.workers, items.len(), o.batch))?;
    let batches: Vec<_> = items.chunks(o.batch).collect();
    let next = AtomicUsize::new(0);
    let total = thread::scope(|scope| -> Result<usize> {
        let handles: Vec<_> = (0..o.workers).map(|worker| {
            let (o, batches, next) = (&o, &batches, &next);
            scope.spawn(move || -> Result<usize> {
                let mut total = 0;
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(items) = batches.get(i) else { return Ok(total); };
                    total += batch(o, worker, items)?;
                }
            })
        }).collect();
        let mut total = 0;
        for handle in handles { total += handle.join().map_err(|_| "sweeper worker panicked")??; }
        Ok(total)
    })?;
    log(&o.log, &format!("ZERO_TOKEN_SWEEPER_DONE | ts={} | total_candidates={total}", timestamp()))?;
    Ok(())
}
