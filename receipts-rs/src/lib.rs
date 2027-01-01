use anyhow::{bail, Context, Result};
use fs2::FileExt;
use rand::RngCore;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub fn root() -> PathBuf {
    env::var_os("LTS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .to_owned()
        })
}
fn repo() -> PathBuf {
    env::var_os("OMA_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("oma_live"))
}
fn receipts() -> PathBuf {
    env::var_os("LTS_RECEIPTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("lts_receipts"))
}
fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}
fn sha(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn valid(path: &str) -> bool {
    Regex::new(r"^(proofs|reductions|statements)/[A-Za-z0-9_.'-]+\.lean$")
        .unwrap()
        .is_match(path)
}
fn validate(path: &str) -> Result<()> {
    if !valid(path) {
        bail!("invalid repository path: {path}")
    }
    Ok(())
}
fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}
fn key() -> PathBuf {
    env::var_os("OMA_SSH_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".ssh/id_ed25519"))
}
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
fn append(path: &Path, line: &str) -> Result<()> {
    let mut data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    data.extend_from_slice(line.as_bytes());
    data.push(b'\n');
    atomic_write(path, &data)?;
    Ok(())
}
fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
fn cell(value: &Value) -> Result<String> {
    let s = text(value);
    if s.contains(['\t', '\r', '\n']) { bail!("invalid delimiter in receipt field") }
    Ok(s)
}
fn lock(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    FileExt::lock_exclusive(&f)?;
    Ok(f)
}
#[derive(Clone)]
struct Item {
    path: String,
    data: String,
    pr: u64,
}
fn done() -> HashSet<(String, String)> {
    fs::read_to_string(receipts().join("receipts.tsv"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let p: Vec<_> = l.split('\t').collect();
            if p.len() >= 7
                && [
                    "receipt",
                    "already_received",
                    "identical_to_an_earlier_receipt",
                ]
                .contains(&p[6])
            {
                Some((p[4].into(), p[5].into()))
            } else {
                None
            }
        })
        .collect()
}
fn submit(items: &[Item], model: &str) -> Result<(u16, Value)> {
    let mut ordered = items.to_vec();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let mut manifest=format!("lefttosolve submission v1\nhandle faddat\nagent antigravity\nmodel {model}\ntime {}\nnonce {nonce}\nconsent I publish these files under the Apache License 2.0, as when opening a pull request to lefttosolve2/open-math-agents (consent v1)\n",chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"));
    let mut files = BTreeMap::new();
    for i in &ordered {
        validate(&i.path)?;
        if files.insert(i.path.clone(), i.data.clone()).is_some() {
            bail!("duplicate path: {}", i.path)
        }
        let mut blob = sha1::Sha1::new();
        blob.update(format!("blob {}\0", i.data.len()));
        blob.update(i.data.as_bytes());
        manifest.push_str(&format!(
            "file {} {:x} {}\n",
            i.path,
            blob.finalize(),
            sha(i.data.as_bytes())
        ));
    }
    if items.is_empty() {
        bail!("no files supplied")
    }
    let temp = tempfile::tempdir()?;
    let mp = temp.path().join("manifest");
    fs::write(&mp, &manifest)?;
    let mut signer = Command::new("ssh-keygen");
    signer.args(["-Y", "sign", "-q", "-f"])
        .arg(key())
        .args(["-n", "lefttosolve-submit"])
        .arg(&mp)
        .stdin(Stdio::null());
    let (sign_rc, _, sign_err) = run(signer, 60)?;
    if sign_rc != 0 {
        bail!("ssh-keygen signing failed: {sign_err}")
    }
    let sig = fs::read_to_string(mp.with_extension("sig"))?;
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .post("https://lefttosolve.com/api/submit")
        .header("User-Agent", "oma-site-submit/1.0")
        .json(&json!({"manifest":manifest,"signature":sig,"files":files}))
        .send()?;
    let code = response.status().as_u16();
    let raw = response.text()?;
    let out: Value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
    fs::create_dir_all(receipts())?;
    let _guard = lock(&receipts().join(".archive.lock"))?;
    let now = epoch() as u64;
    let transactions = receipts().join("transactions");
    fs::create_dir_all(&transactions)?;
    let metadata: Vec<_> = items.iter().map(|i| json!({"path":i.path,"pr":i.pr,"sha256":sha(i.data.as_bytes())})).collect();
    atomic_write(&transactions.join(format!("{now}_{nonce}.json")), &serde_json::to_vec(&json!({"ts":now,"code":code,"manifest":manifest,"signature":sig,"response":out,"files":metadata}))?)?;
    append(&receipts().join("raw_responses.jsonl"),&json!({"ts":now,"code":code,"submission":out["submission"],"mode":out["mode"],"manifest":manifest,"signature":sig,"response":out}).to_string())?;
    let tsv = receipts().join("receipts.tsv");
    if !tsv.exists() {
        append(
            &tsv,
            "timestamp\tsubmission_id\tmode\tpr_number\tpath\tsha256\tstatus\treceipt_seq",
        )?;
    }
    if code == 200 && out["ok"] == true {
        let mut lines = Vec::new();
        let mut seen = HashSet::new();
        for (field, seq) in [("receipts", "seq"), ("rejected", "receipt")] {
            for r in out[field].as_array().into_iter().flatten() {
                let p = r["path"].as_str().context("receipt path must be a string")?;
                validate(p)?;
                let it = items.iter().find(|i| i.path == p).context("response contains an unsubmitted path")?;
                if !seen.insert(p) { bail!("response contains duplicate path: {p}") }
                let status = if field == "receipts" {
                    "receipt".into()
                } else {
                    cell(&r["reason"])?
                };
                lines.push(format!(
                        "{now}\t{}\t{}\t{}\t{p}\t{}\t{status}\t{}",
                        cell(&out["submission"] )?,
                        cell(&out["mode"] )?,
                        it.pr,
                        sha(it.data.as_bytes()),
                        cell(&r[seq])?
                    ));
            }
        }
        if !lines.is_empty() { append(&tsv, &lines.join("\n"))?; }
    }
    Ok((code, out))
}
fn one(path: &str, file: &str) -> Result<Item> {
    validate(path)?;
    Ok(Item {
        path: path.into(),
        data: fs::read_to_string(file).with_context(|| format!("reading {file}"))?,
        pr: 0,
    })
}
pub fn submit_files(args: &[String]) -> Result<()> {
    let mut items = vec![];
    for arg in args {
        let (p, f) = arg
            .split_once('=')
            .context("expected repo_path=local_path")?;
        items.push(one(p, f)?);
    }
    let (code, out) = submit(&items, "gemini-4-hydrogen")?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    if code != 200 || out["ok"] != true {
        bail!("HTTP {code}: submission unsuccessful")
    };
    Ok(())
}
fn batches(items: Vec<Item>, model: &str) -> Result<()> {
    let mut batch = vec![];
    let mut bytes = 0;
    let mut groups = vec![];
    for item in items {
        if !batch.is_empty() && (batch.len() >= 40 || bytes + item.data.len() > 5_500_000) {
            groups.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes += item.data.len();
        batch.push(item);
    }
    if !batch.is_empty() {
        groups.push(batch)
    }
    let n = groups.len();
    for (idx, b) in groups.into_iter().enumerate() {
        loop {
            let (code, out) = submit(&b, model)?;
            if code == 429 {
                thread::sleep(Duration::from_secs(300));
                continue;
            }
            println!("Batch {}/{} HTTP {}: {}", idx + 1, n, code, out);
            if code != 200 || out["ok"] != true {
                bail!("batch rejected; remaining batches preserved on disk")
            };
            break;
        }
        if idx + 1 < n {
            thread::sleep(Duration::from_secs(65))
        }
    }
    Ok(())
}
pub fn submit_all() -> Result<()> {
    let main = env::var_os("LTS_MAIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("ipfs_cid_audit/upstream_main"));
    let dirs: Vec<PathBuf> = env::var_os("LTS_SOURCE_DIRS")
        .map(|v| env::split_paths(&v).collect())
        .unwrap_or_else(|| {
            [
                "watch/prefiled",
                "watch/backlog",
                "watch/grok",
                "watch/unsent_o16",
                "work_o18/proofs",
                "work_agy/dz_collab",
            ]
            .iter()
            .map(|d| root().join(d))
            .collect()
        });
    let done = done();
    let mut candidates: BTreeMap<String, Item> = BTreeMap::new();
    let red = Regex::new(r"\.R\d+$")?;
    let hyp = Regex::new(r"^(.+\.R\d+)\.H\d+$")?;
    let sorry = Regex::new(r"\b(sorry|admit)\b")?;
    for dir in dirs {
        for entry in walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let name = entry.file_name().to_string_lossy();
            let Some(id) = name.strip_suffix(".lean") else {
                continue;
            };
            let rel = format!(
                "{}/{}",
                if red.is_match(id) {
                    "reductions"
                } else {
                    "proofs"
                },
                name
            );
            if !valid(&rel) || main.join(&rel).exists() {
                continue;
            }
            let base = if rel.starts_with("reductions/") {
                red.replace(id, "").into_owned()
            } else {
                id.to_string()
            };
            let prereq = if let Some(c) = hyp.captures(&base) {
                format!("reductions/{}.lean", &c[1])
            } else {
                format!("statements/{base}.lean")
            };
            if !main.join(prereq).exists() {
                continue;
            }
            let Ok(data) = fs::read_to_string(entry.path()) else {
                continue;
            };
            if data.len() < 40
                || data
                    .lines()
                    .any(|l| sorry.is_match(l.split("--").next().unwrap_or("")))
                || done.contains(&(rel.clone(), sha(data.as_bytes())))
            {
                continue;
            }
            if candidates
                .get(&rel)
                .map(|i| i.data.len() <= data.len())
                .unwrap_or(false)
            {
                continue;
            }
            candidates.insert(
                rel.clone(),
                Item {
                    path: rel,
                    data,
                    pr: 0,
                },
            );
        }
    }
    println!("Eligible local files: {}", candidates.len());
    batches(candidates.into_values().collect(), "claude-opus-and-gemini")
}
pub fn submit_open() -> Result<()> {
    let snapshot: Value =
        serde_json::from_slice(&fs::read(receipts().join("open_prs_snapshot.json"))?)?;
    let exported = env::var_os("LTS_PR_EXPORT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| receipts().join("pr_exports"));
    let mut items: BTreeMap<String, Item> = BTreeMap::new();
    let done = done();
    for pr in snapshot.as_array().context("snapshot must be an array")? {
        let num = pr["number"].as_u64().context("missing PR number")?;
        for path in pr["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            validate(path)?;
            let local = exported.join(num.to_string()).join(path);
            let data = fs::read_to_string(&local).with_context(|| {
                format!(
                    "exported PR file missing: {} (no GitHub access is performed)",
                    local.display()
                )
            })?;
            if items.get(path).map(|i| i.pr >= num).unwrap_or(false) {
                continue;
            }
            items.insert(
                path.into(),
                Item {
                    path: path.into(),
                    data,
                    pr: num,
                },
            );
        }
    }
    let pending = items
        .into_values()
        .filter(|i| !done.contains(&(i.path.clone(), sha(i.data.as_bytes()))))
        .collect();
    batches(pending, "gemini-4-neon")
}
pub fn fetch_rel(rel: &str) -> Result<String> {
    validate(rel)?;
    let dest = repo().join(rel);
    if dest.is_file() {
        return Ok(fs::read_to_string(dest)?);
    }
    let cache = env::var_os("LTS_CACHE_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("work_agy"));
    let data = fs::read_to_string(cache.join(rel)).with_context(|| {
        format!("{rel} unavailable locally; populate OMA_REPO or LTS_CACHE_REPO")
    })?;
    fs::create_dir_all(dest.parent().unwrap())?;
    let mut tmp = tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
    tmp.write_all(data.as_bytes())?;
    tmp.persist(dest)?;
    Ok(data)
}
pub fn fetch(args: &[String]) -> Result<()> {
    for pid in args {
        let rel = if pid.starts_with("statements/")
            || pid.starts_with("reductions/")
            || pid.starts_with("proofs/")
        {
            if pid.ends_with(".lean") {
                pid.clone()
            } else {
                format!("{pid}.lean")
            }
        } else if pid.contains(".R") {
            let id = if pid.rsplit_once(".R").unwrap().1.contains(".H") {
                pid.rsplit_once(".H").unwrap().0
            } else {
                pid
            };
            format!("reductions/{id}.lean")
        } else {
            format!("statements/{pid}.lean")
        };
        println!("=== {pid} ===\n{}", fetch_rel(&rel)?);
    }
    Ok(())
}
fn slot(remote: bool) -> Result<(File, usize, PathBuf)> {
    let slots = repo().join(".oma/slots");
    let n = if remote { 6 } else { 2 };
    loop {
        let mut any = false;
        for i in 0..n {
            let fc = slots.join(format!("fc_{i}"));
            if !remote && !fc.is_dir() {
                continue;
            }
            any = true;
            let p = env::temp_dir().join(if remote {
                format!("onnig_remote_slot_{i}.lock")
            } else {
                format!("oma_live_slot_{i}.lock")
            });
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(p)?;
            if f.try_lock_exclusive().is_ok() {
                return Ok((f, i, fc));
            }
        }
        if !any {
            return Ok((
                lock(&env::temp_dir().join("oma_live_check.lock"))?,
                0,
                repo().join(".oma/formal-conjectures"),
            ));
        }
        thread::sleep(Duration::from_millis(500));
    }
}
fn run(mut cmd: Command, seconds: u64) -> Result<(i32, String, String)> {
    let out = tempfile::tempfile()?;
    let err = tempfile::tempfile()?;
    cmd.stdout(out.try_clone()?).stderr(err.try_clone()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > Duration::from_secs(seconds) {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            bail!("command timed out after {seconds}s")
        };
        thread::sleep(Duration::from_millis(100));
    };
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    use std::io::{Seek, SeekFrom};
    let mut out = out;
    let mut err = err;
    out.seek(SeekFrom::Start(0))?;
    err.seek(SeekFrom::Start(0))?;
    let mut ob = vec![];
    let mut eb = vec![];
    out.read_to_end(&mut ob)?;
    err.read_to_end(&mut eb)?;
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&ob).into(),
        String::from_utf8_lossy(&eb).into(),
    ))
}
fn prereqs(path: &str) -> Result<Vec<String>> {
    let base = path.rsplit('/').next().unwrap().trim_end_matches(".lean");
    let mut parts = base.split(".R");
    let root = parts.next().unwrap();
    let mut rels = vec![format!("statements/{root}.lean")];
    let mut acc = root.to_string();
    for part in parts {
        if let Some((n, _)) = part.split_once(".H") {
            rels.push(format!("reductions/{acc}.R{n}.lean"));
            acc = format!("{acc}.R{part}");
        } else {
            break;
        }
    }
    for rel in &rels {
        fetch_rel(rel)?;
    }
    Ok(rels)
}
struct Restore {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}
impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(data) = &self.previous {
            if let Err(e) = atomic_write(&self.path, data) {
                eprintln!("failed to restore staged file {}: {e:#}", self.path.display());
            }
        } else {
            let _ = fs::remove_file(&self.path);
        }
    }
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn ssh() -> Command {
    let mut c = Command::new("ssh");
    c.arg("-i")
        .arg(key())
        .args([
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=6",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=4",
        ])
        .arg("-o")
        .arg(format!(
            "UserKnownHostsFile={}",
            env::var("LTS_KNOWN_HOSTS")
                .unwrap_or_else(|_| repo().join(".onnig_known_hosts").display().to_string())
        ));
    c.arg(env::var("LTS_REMOTE_HOST").unwrap_or_else(|_| "onnig@192.168.18.214".into()));
    c
}
pub fn check(args: &[String], remote: bool) -> Result<()> {
    if args.len() != 2 {
        bail!(
            "Usage: {} <proofs/id.lean|reductions/id.lean> <local_file.lean>",
            if remote {
                "remote_check_and_submit"
            } else {
                "check_and_submit"
            }
        )
    }
    let path = &args[0];
    validate(path)?;
    if path.starts_with("statements/") { bail!("checker accepts proofs/ or reductions/ paths only") }
    let local = fs::canonicalize(&args[1])?;
    let data = fs::read(&local)?;
    let prereqs = prereqs(path)?;
    let (_slot, index, fc) = slot(remote)?;
    let _stage_lock =
        lock(&env::temp_dir().join(format!("oma_stage_{}.lock", sha(path.as_bytes()))))?;
    let (rc, out, err, verdict) = if remote {
        let mut uploads = prereqs;
        uploads.push(path.clone());
        for rel in uploads {
            let bytes = if rel == *path {
                data.clone()
            } else {
                fs::read(repo().join(&rel))?
            };
            let mut c = ssh();
            c.arg(format!(
                "mkdir -p \"$HOME/oma_live/{}\" && cat > \"$HOME/oma_live/{}\"",
                rel.split('/').next().unwrap(),
                rel
            ));
            let mut input = tempfile::tempfile()?;
            input.write_all(&bytes)?;
            use std::io::{Seek, SeekFrom};
            input.seek(SeekFrom::Start(0))?;
            c.stdin(input);
            let (rc, _, err) = run(c, 30)?;
            if rc != 0 {
                bail!("remote upload failed: {err}")
            }
        }
        let script=format!("set -u\nexport PATH=\"$HOME/.elan/bin:$PATH\"\ncd \"$HOME/oma_live\" || exit 1\nREPO_PATH={}\nVERDICT=\"/tmp/oma_verdict_$$.json\"\ntrap 'rm -f \"$VERDICT\"' EXIT\nOMA_FC=\"$HOME/oma_work/slots/fc_{index}\" timeout -k 10 540 ./tools/check.sh \"$REPO_PATH\" \"$VERDICT\"\nRC=$?\necho '===VERDICT_BEGIN==='\ncat \"$VERDICT\" 2>/dev/null || echo '{{}}'\necho '\n===VERDICT_END==='\nexit $RC",quote(path));
        let mut c = ssh();
        let marker = format!("{:032x}", rand::random::<u128>());
        let begin = format!("===VERDICT_BEGIN_{marker}===");
        let end = format!("===VERDICT_END_{marker}===");
        c.arg(script.replace("===VERDICT_BEGIN===", &begin).replace("===VERDICT_END===", &end));
        let (rc, out, err) = run(c, 600)?;
        let v = out
            .rsplit_once(&begin)
            .and_then(|(_, s)| s.split_once(&end).map(|(json, _)| json))
            .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
            .unwrap_or(json!({}));
        (rc, out, err, v)
    } else {
        let staged = repo().join(path);
        fs::create_dir_all(staged.parent().unwrap())?;
        let base = fs::canonicalize(repo())?;
        if !fs::canonicalize(staged.parent().unwrap())?.starts_with(&base) {
            bail!("staging directory escapes repository")
        }
        if fs::symlink_metadata(&staged).map(|m|m.file_type().is_symlink()).unwrap_or(false) {
            bail!("refusing to stage over a symlink")
        }
        let _restore = Restore {
            path: staged.clone(),
            previous: match fs::read(&staged) {
                Ok(data) => Some(data),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
        };
        atomic_write(&staged, &data)?;
        let temp = tempfile::tempdir()?;
        let verdict = temp.path().join("verdict.json");
        let mut c = Command::new("./tools/check.sh");
        c.current_dir(repo())
            .arg(path)
            .arg(&verdict)
            .env("OMA_FC", fc)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    home().join(".elan/bin").display(),
                    env::var("PATH").unwrap_or_default()
                ),
            );
        let (rc, out, err) = run(c, 300)?;
        let v = fs::read(&verdict)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(json!({}));
        (rc, out, err, v)
    };
    println!(
        "CHECK_RC: {rc}\nVERDICT: {}",
        serde_json::to_string_pretty(&verdict)?
    );
    if rc != 0 || !verdict.is_object() || verdict["verdict"] != "accepted" {
        eprintln!(
            "STDOUT: {}\nSTDERR: {}",
            out.chars()
                .rev()
                .take(1500)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>(),
            err.chars()
                .rev()
                .take(1500)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        );
        bail!("verification failed")
    }
    drop(_stage_lock);
    drop(_slot);
    let temp = tempfile::tempdir()?;
    let verified = temp.path().join("verified.lean");
    fs::write(&verified, data)?;
    enqueue(path, &verified)
}
fn enqueue(path: &str, local: &Path) -> Result<()> {
    validate(path)?;
    let data = fs::read(local)?;
    if done().contains(&(path.into(), sha(&data))) {
        println!("SKIP_ALREADY_RECEIPTED: {path}");
        return Ok(());
    }
    let dir = repo().join("submit_queue");
    fs::create_dir_all(&dir)?;
    let id = format!(
        "{}_{}_{}",
        (epoch() * 1000.) as u64,
        std::process::id(),
        sha(&data)
    );
    let proof = dir.join(format!("{id}.lean"));
    atomic_write(&proof, &data)?;
    let ticket = dir.join(format!("{id}.json"));
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut tmp, &json!({"repo_path":path,"local_file":proof}))?;
    tmp.as_file().sync_all()?;
    tmp.persist(&ticket)?;
    File::open(&dir)?.sync_all()?;
    while ticket.exists() {
        let guard = lock(&env::temp_dir().join("oma_live_submit.lock"))?;
        if !ticket.exists() {
            break;
        }
        let ts = env::temp_dir().join("oma_live_last_post.ts");
        let last = fs::read_to_string(&ts)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(0.);
        let wait = 65. - (epoch() - last);
        if wait > 0. {
            drop(guard);
            thread::sleep(Duration::from_secs_f64(wait.min(5.)));
            continue;
        }
        let mut paths: Vec<_> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map(|e| e == "json").unwrap_or(false))
            .collect();
        paths.sort();
        let mut chosen = vec![];
        let mut seen = HashSet::new();
        for t in paths {
            let v: Value = serde_json::from_slice(&fs::read(&t)?)?;
            let p = v["repo_path"].as_str().context("invalid queue path")?;
            let f = v["local_file"]
                .as_str()
                .context("invalid queue local file")?;
            if seen.insert(p.to_string()) {
                chosen.push((t, one(p, f)?));
            }
            if chosen.len() >= 50 {
                break;
            }
        }
        atomic_write(&ts, epoch().to_string().as_bytes())?;
        let items: Vec<_> = chosen.iter().map(|(_, i)| i.clone()).collect();
        let included_own_ticket = chosen.iter().any(|(t, _)| t == &ticket);
        let (code, out) = submit(&items, "gemini-4-hydrogen")?;
        println!("BATCH_SUBMIT ({} files): {out}", items.len());
        if code == 429 || code == 503 {
            drop(guard);
            thread::sleep(Duration::from_secs(30));
            continue;
        }
        if code != 200 || out["ok"] != true {
            bail!("HTTP {code}: queued files retained")
        }
        let acknowledged: HashSet<String> = ["receipts", "rejected"]
            .iter()
            .flat_map(|field| out[*field].as_array().into_iter().flatten())
            .filter_map(|v| v["path"].as_str().map(str::to_owned))
            .collect();
        for (t, i) in chosen {
            if acknowledged.contains(&i.path) {
                fs::remove_file(t)?;
            }
        }
        if included_own_ticket && !acknowledged.contains(path) && ticket.exists() {
            bail!("submission omitted queued path; ticket retained")
        }
    }
    let status = fs::read_to_string(receipts().join("receipts.tsv"))?;
    if let Some(line) = status
        .lines()
        .rev()
        .find(|l| l.split('\t').nth(4) == Some(path) && l.split('\t').nth(5) == Some(sha(&data).as_str()))
    {
        println!("RECEIPT_CONFIRMED: {line}");
        if !done().contains(&(path.into(), sha(&data))) {
            bail!("submission was rejected")
        }
    } else { bail!("queue ticket disappeared without matching receipt") }
    Ok(())
}
pub fn flush(args: &[String]) -> Result<()> {
    if args.len() != 2 {
        bail!("Usage: flush_submit_queue <repo_path> <local_file>")
    }
    enqueue(&args[0], Path::new(&args[1]))
}
pub fn entry(name: &str) {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{name}: Rust Left to Solve helper. submit_files: repo_path=local_file ...; fetch_stmt: id ...; check_and_submit, remote_check_and_submit, flush_submit_queue: repo_path local_file. Environment: LTS_ROOT, OMA_REPO, LTS_RECEIPTS_DIR, OMA_SSH_KEY. See README.md.");
        return;
    }
    let result = match name {
        "submit_files" => submit_files(&args),
        "submit_all_local_to_lts" => submit_all(),
        "submit_open_prs_to_lts" => submit_open(),
        "fetch_stmt" => fetch(&args),
        "check_and_submit" => check(&args, false),
        "remote_check_and_submit" => check(&args, true),
        "flush_submit_queue" => flush(&args),
        _ => unreachable!(),
    };
    if let Err(e) = result {
        eprintln!("{e:#}");
        std::process::exit(1)
    }
}
