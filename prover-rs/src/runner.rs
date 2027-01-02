use super::*;
use regex::Regex;
use std::{
    process::{Output, Stdio},
    time::{Duration, Instant},
};
#[derive(Default, Clone, Copy)]
struct Usage {
    incomplete: bool,
    input: u64,
    write: u64,
    cache: u64,
    output: u64,
}
impl Usage {
    fn total(self) -> u64 {
        self.input + self.write + self.cache + self.output
    }
    fn add(&mut self, o: Self) {
        self.incomplete |= o.incomplete;
        self.input += o.input;
        self.write += o.write;
        self.cache += o.cache;
        self.output += o.output;
    }
    fn value(self) -> V {
        json!({"input_tokens":self.input,"cache_write_tokens":self.write,"cache_read_tokens":self.cache,"output_tokens":self.output})
    }
    fn cost(self, cfg: &V, triage: bool) -> Option<f64> {
        if self.incomplete {
            return None;
        }
        if self.total() == 0 {
            return Some(0.);
        }
        let p = prices(cfg, triage)?;
        let usd = (self.input as f64 * p[0]
            + self.write as f64 * p[1]
            + self.cache as f64 * p[2]
            + self.output as f64 * p[3])
            / 1e6;
        usd.is_finite().then_some(usd)
    }
}

fn prices(cfg: &V, triage: bool) -> Option<[f64; 4]> {
    let model = s(cfg, if triage { "triage_model" } else { "model" });
    if model.is_empty() {
        return None;
    }
    let provider = if triage {
        cfg["triage_provider"]
            .as_str()
            .unwrap_or(s(cfg, "provider"))
    } else {
        s(cfg, "provider")
    };
    let route = if triage {
        cfg.get("triage_overrides").unwrap_or(cfg)
    } else {
        cfg
    };
    let same_route = provider == s(cfg, "provider") && route.get("base_url") == cfg.get("base_url");
    let own_price = triage && cfg["triage_overrides"].get("pricing").is_some();
    let pricing = if own_price {
        route.get("pricing")
    } else {
        cfg.get("pricing")
    };
    let defaults = [
        ("claude-opus-4-6", [15., 18.75, 1.5, 75.]),
        ("claude-sonnet-4-6", [3., 3.75, 0.3, 15.]),
        ("claude-haiku-4-5", [1., 1.25, 0.1, 5.]),
        ("claude-opus-4-5", [15., 18.75, 1.5, 75.]),
        ("claude-sonnet-4-5", [3., 3.75, 0.3, 15.]),
        ("gpt-5", [1.25, 1.25, 0.125, 10.]),
        ("gemini-2.5-pro", [1.25, 1.25, 0.31, 10.]),
        ("gemini-2.5-flash", [0.15, 0.15, 0.0375, 0.6]),
    ];
    let catalog = cfg.get("aa_slug").is_some() || route.get("aa_slug").is_some();
    let p = if let Some(pricing) = pricing {
        let map = pricing.as_object()?;
        let flat = map.contains_key("input") || map.contains_key("output");
        let entry = if flat {
            if !own_price && (!same_route || model != s(cfg, "model")) {
                return None;
            }
            if map.values().any(V::is_object) {
                return None;
            }
            pricing
        } else {
            if !own_price && !same_route && model == s(cfg, "model") {
                return None;
            }
            map.get(model)?
        };
        let rate = |v: &V| v.as_f64().filter(|r| r.is_finite() && *r >= 0.);
        let input = rate(entry.get("input")?)?;
        let output = rate(entry.get("output")?)?;
        if catalog && input == 0. && output == 0. {
            return None;
        }
        let cache = |key| entry.get(key).map_or(Some(input), rate);
        [input, cache("cache_write")?, cache("cache_read")?, output]
    } else {
        if catalog {
            return None;
        }
        // Never apply standard provider rates to a reseller or a similarly named model.
        let url = route.get("base_url").and_then(V::as_str);
        match provider {
            "anthropic"
                if model.starts_with("claude-")
                    && url.is_none_or(|u| u == "https://api.anthropic.com/v1/messages") => {}
            "openai" | "openai_compat"
                if model == "gpt-5"
                    && url.is_none_or(|u| u == "https://api.openai.com/v1/chat/completions") => {}
            "gemini" if model.starts_with("gemini-") => {}
            _ => return None,
        }
        defaults.iter().find(|(k, _)| *k == model)?.1
    };
    Some(p)
}

pub fn pricing(path: &Path) -> Result<()> {
    let files = if path.is_dir() {
        entries(path)?
            .into_iter()
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .collect()
    } else {
        vec![path.to_owned()]
    };
    anyhow::ensure!(!files.is_empty(), "No JSON configurations found");
    let mut rows = vec![];
    for file in files {
        let cfg = read(&file)?;
        for triage in [false, true] {
            let model = s(&cfg, if triage { "triage_model" } else { "model" });
            if triage && model.is_empty() {
                continue;
            }
            let rates = prices(&cfg, triage).map(|[input,write,cache,output]| {
                json!({"input":input,"cache_write":write,"cache_read":cache,"output":output})
            });
            rows.push(json!({"config":file.file_name().unwrap_or_default().to_string_lossy(),"model":model,"triage":triage,"usd_per_million":rates}));
        }
    }
    println!("{}", serde_json::to_string_pretty(&rows)?);
    Ok(())
}
fn llm(
    provider: &str,
    model: &str,
    system: &str,
    messages: &[V],
    cfg: &V,
    max: u64,
    temp: Option<f64>,
) -> Result<(String, Usage)> {
    let key_env = cfg["api_key_env"].as_str().unwrap_or(match provider {
        "anthropic" => "ANTHROPIC_API_KEY",
        "gemini" => "GEMINI_API_KEY",
        _ => "OPENAI_API_KEY",
    });
    let key = std::env::var(key_env).with_context(|| format!("Missing env var {key_env}"))?;
    anyhow::ensure!(!key.is_empty(), "Missing env var {key_env}");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(180))
        .build()?;
    let mut u = Usage::default();
    let (request, payload) = match provider {
        "anthropic" => {
            let cache = cfg["prompt_caching"].as_bool().unwrap_or(true);
            let sys = if cache {
                json!([{"type":"text","text":system,"cache_control":{"type":"ephemeral"}}])
            } else {
                json!(system)
            };
            let mut msgs = messages.to_vec();
            if cache && !msgs.is_empty() && s(&msgs[0], "role") == "user" {
                msgs[0]["content"] = json!([{"type":"text","text":msgs[0]["content"],"cache_control":{"type":"ephemeral"}}]);
            }
            let mut payload = json!({"model":model,"max_tokens":max,"system":sys,"messages":msgs});
            let budget = n(cfg, "thinking_budget_tokens") as u64;
            if budget > 0 {
                payload["thinking"] = json!({"type":"enabled","budget_tokens":budget});
                payload["max_tokens"] = json!(max.max(budget + 2048));
            } else if let Some(t) = temp {
                payload["temperature"] = json!(t);
            }
            (
                client
                    .post(
                        cfg["base_url"]
                            .as_str()
                            .unwrap_or("https://api.anthropic.com/v1/messages"),
                    )
                    .header("x-api-key", &key)
                    .header("anthropic-version", "2023-06-01"),
                payload,
            )
        }
        "openai" | "openai_compat" => {
            let mut msgs = vec![json!({"role":"system","content":system})];
            msgs.extend_from_slice(messages);
            let mut payload = json!({"model":model,"messages":msgs,"max_completion_tokens":max});
            if !s(cfg, "reasoning_effort").is_empty() {
                payload["reasoning_effort"] = cfg["reasoning_effort"].clone();
            } else if let Some(t) = temp {
                payload["temperature"] = json!(t);
            }
            (
                client
                    .post(
                        cfg["base_url"]
                            .as_str()
                            .unwrap_or("https://api.openai.com/v1/chat/completions"),
                    )
                    .bearer_auth(&key),
                payload,
            )
        }
        "gemini" => {
            let contents:Vec<_>=messages.iter().map(|m|json!({"role":if s(m,"role")=="user"{"user"}else{"model"},"parts":[{"text":m["content"]}]})).collect();
            let mut p = json!({"systemInstruction":{"parts":[{"text":system}]},"contents":contents,"generationConfig":{"maxOutputTokens":max}});
            if let Some(t) = temp {
                p["generationConfig"]["temperature"] = json!(t);
            }
            (client.post(format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent")).header("x-goog-api-key",&key),p)
        }
        _ => anyhow::bail!("Unsupported provider: {provider}"),
    };
    let response = request
        .json(&payload)
        .send()
        .map_err(|e| anyhow::anyhow!("Provider request failed: {}", e.without_url()))?;
    let status = response.status();
    let body = response.text()?;
    anyhow::ensure!(
        status.is_success(),
        "Provider HTTP {}: {}",
        status,
        body.replace(&key, "[REDACTED]")
            .chars()
            .take(500)
            .collect::<String>()
    );
    let r: V = serde_json::from_str(&body)?;
    let text = match provider {
        "anthropic" => {
            let a = &r["usage"];
            u.incomplete = !a["input_tokens"].is_u64() || !a["output_tokens"].is_u64();
            u.input = n(a, "input_tokens") as u64;
            u.write = n(a, "cache_creation_input_tokens") as u64;
            u.cache = n(a, "cache_read_input_tokens") as u64;
            u.output = n(a, "output_tokens") as u64;
            r["content"]
                .as_array()
                .context("missing content")?
                .iter()
                .filter(|b| s(b, "type") == "text")
                .map(|b| s(b, "text"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "gemini" => {
            let a = &r["usageMetadata"];
            u.incomplete = !a["promptTokenCount"].is_u64() || !a["candidatesTokenCount"].is_u64();
            u.cache = n(a, "cachedContentTokenCount") as u64;
            u.input = (n(a, "promptTokenCount") as u64).saturating_sub(u.cache);
            u.output = (n(a, "candidatesTokenCount") + n(a, "thoughtsTokenCount")) as u64;
            r["candidates"][0]["content"]["parts"]
                .as_array()
                .context("missing candidate")?
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => {
            let a = &r["usage"];
            u.incomplete = !a["prompt_tokens"].is_u64() || !a["completion_tokens"].is_u64();
            u.cache = n(&a["prompt_tokens_details"], "cached_tokens") as u64;
            u.input = (n(a, "prompt_tokens") as u64).saturating_sub(u.cache);
            u.output = n(a, "completion_tokens") as u64;
            r["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .to_owned()
        }
    };
    Ok((text.trim().into(), u))
}
const DEFAULT_LEAN_MAX_MEM_MIB: u64 = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LeanLimits {
    max_mem_bytes: Option<u64>,
    max_cpu_secs: Option<u64>,
}

impl LeanLimits {
    fn parse_limit(raw: Option<&str>, default_val: u64) -> Option<u64> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => match s.parse::<u64>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(_) => Some(default_val),
            },
            None => Some(default_val),
        }
    }

    fn from_values(mem_mib: Option<&str>, cpu_sec: Option<&str>, fallback_cpu_secs: u64) -> Self {
        let max_mem_bytes = Self::parse_limit(mem_mib, DEFAULT_LEAN_MAX_MEM_MIB)
            .map(|mib| mib.saturating_mul(1024 * 1024));
        let max_cpu_secs = Self::parse_limit(cpu_sec, fallback_cpu_secs.max(1));
        Self {
            max_mem_bytes,
            max_cpu_secs,
        }
    }

    fn from_env(fallback_cpu_secs: u64) -> Self {
        let mem = std::env::var("LTS_LEAN_MAX_MEM_MIB").ok();
        let cpu = std::env::var("LTS_LEAN_MAX_CPU_SEC").ok();
        Self::from_values(mem.as_deref(), cpu.as_deref(), fallback_cpu_secs)
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pgid) = i32::try_from(pid) {
        if pgid > 0 {
            // SAFETY: `cmd.process_group(0)` placed the child in its own process group whose
            // PGID equals the child's PID (`pgid > 0`). Passing `-pgid` signals only that
            // child process group and cannot target PID 0, -1, or the parent process group.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

fn exit_code_of(status: &std::process::ExitStatus) -> Option<i32> {
    if let Some(code) = status.code() {
        return Some(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|sig| 128 + sig)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
fn apply_rlimit_as(limit: libc::rlim_t) -> std::io::Result<()> {
    let mut cur = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `cur` is a valid aligned `libc::rlimit` struct; `getrlimit` is
    // async-signal-safe and writes only into `cur`.
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut cur) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let clamped = if cur.rlim_max == libc::RLIM_INFINITY {
        limit
    } else {
        limit.min(cur.rlim_max)
    };
    let next = libc::rlimit {
        rlim_cur: clamped,
        rlim_max: clamped,
    };
    // SAFETY: `next` satisfies `rlim_cur <= rlim_max <= cur.rlim_max`; `setrlimit`
    // is async-signal-safe and applies only to the forked child process.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &next) } != 0 {
        let err = std::io::Error::last_os_error();
        // macOS XNU returns EINVAL for RLIMIT_AS modifications due to dyld shared cache
        // virtual mappings; enforce strictly on Linux while allowing spawn on macOS.
        if err.raw_os_error() == Some(libc::EINVAL) && cfg!(target_os = "macos") {
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(unix)]
fn apply_rlimit_cpu(limit: libc::rlim_t) -> std::io::Result<()> {
    let mut cur = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `cur` is a valid aligned `libc::rlimit` struct; `getrlimit` is
    // async-signal-safe and writes only into `cur`.
    if unsafe { libc::getrlimit(libc::RLIMIT_CPU, &mut cur) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let clamped = if cur.rlim_max == libc::RLIM_INFINITY {
        limit
    } else {
        limit.min(cur.rlim_max)
    };
    let next = libc::rlimit {
        rlim_cur: clamped,
        rlim_max: clamped,
    };
    // SAFETY: `next` satisfies `rlim_cur <= rlim_max <= cur.rlim_max`; `setrlimit`
    // is async-signal-safe and applies only to the forked child process.
    if unsafe { libc::setrlimit(libc::RLIMIT_CPU, &next) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn timed(cmd: &mut Command, seconds: u64) -> Result<Output> {
    timed_with_limits(cmd, seconds, None)
}

fn timed_with_limits(cmd: &mut Command, seconds: u64, limits: Option<LeanLimits>) -> Result<Output> {
    use std::io::{Seek, SeekFrom};
    use std::sync::atomic::{AtomicU64, Ordering};
    static CAPTURE_ID: AtomicU64 = AtomicU64::new(0);
    struct Capture {
        file: fs::File,
        path: PathBuf,
    }
    impl Drop for Capture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }
    fn capture() -> Result<Capture> {
        for _ in 0..100 {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "lts_capture_{}_{}_{}",
                std::process::id(),
                stamp,
                CAPTURE_ID.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = fs::OpenOptions::new();
            options.create_new(true).read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => return Ok(Capture { file, path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("could not allocate command capture file")
    }
    fn bytes(capture: &mut Capture) -> Result<Vec<u8>> {
        // Snapshot the length: descendants cannot extend this read indefinitely.
        let length = capture.file.metadata()?.len();
        capture.file.seek(SeekFrom::Start(0))?;
        let mut result = Vec::new();
        (&mut capture.file).take(length).read_to_end(&mut result)?;
        Ok(result)
    }
    let mut stdout = capture()?;
    let mut stderr = capture()?;
    cmd.stdout(Stdio::from(stdout.file.try_clone()?))
        .stderr(Stdio::from(stderr.file.try_clone()?));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        if let Some(lim) = limits {
            let mem_rlim = lim
                .max_mem_bytes
                .map(|b| libc::rlim_t::try_from(b).unwrap_or(libc::RLIM_INFINITY));
            let cpu_rlim = lim
                .max_cpu_secs
                .map(|s| libc::rlim_t::try_from(s).unwrap_or(libc::RLIM_INFINITY));
            if mem_rlim.is_some() || cpu_rlim.is_some() {
                // SAFETY: The closure runs in the forked child before `exec` and executes
                // only async-signal-safe `getrlimit`/`setrlimit` syscalls on pre-computed
                // `Copy` integers with no heap allocation, locks, or Rust std I/O.
                unsafe {
                    cmd.pre_exec(move || {
                        if let Some(mem) = mem_rlim {
                            apply_rlimit_as(mem)?;
                        }
                        if let Some(cpu) = cpu_rlim {
                            apply_rlimit_cpu(cpu)?;
                        }
                        Ok(())
                    });
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = limits;
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                #[cfg(unix)]
                kill_process_group(child.id());
                return Ok(Output {
                    status,
                    stdout: bytes(&mut stdout)?,
                    stderr: bytes(&mut stderr)?,
                });
            }
            Ok(None) => {}
            Err(error) => {
                #[cfg(unix)]
                kill_process_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
        if start.elapsed() >= Duration::from_secs(seconds) {
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Command timed out after {seconds}s");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn helper(name: &str, oma: &Path) -> PathBuf {
    let env = format!("LTS_{}_BIN", name.to_uppercase());
    if let Some(p) = std::env::var_os(env) {
        return p.into();
    }
    let root = oma.parent().unwrap_or(Path::new("."));
    let mut candidates = Vec::new();
    if let Some(workspace_root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        candidates.push(
            workspace_root
                .join("receipts-rs/target/release")
                .join(name),
        );
        candidates.push(workspace_root.join("receipts-rs/target/debug").join(name));
    }
    candidates.push(oma.join(name));
    candidates.push(root.join("lts_harness/receipts-rs/target/debug").join(name));
    candidates.push(
        root.join("lts_harness/receipts-rs/target/release")
            .join(name),
    );
    for p in candidates {
        if p.exists() {
            return p;
        }
    }
    name.into()
}
fn statement(oma: &Path, item: &V) -> Result<(String, String)> {
    let id = s(item, "id");
    let sanitize = Regex::new("[^A-Za-z0-9]")?;
    if s(item, "target_type") == "root" {
        let out = timed(
            Command::new(helper("fetch_stmt", oma))
                .arg(id)
                .env("OMA_REPO", oma),
            30,
        )?;
        anyhow::ensure!(
            out.status.success(),
            "fetch_stmt failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let module = format!("S_{}", sanitize.replace_all(id, "_"));
        Ok((String::from_utf8_lossy(&out.stdout).into_owned(),format!("Target file: proofs/{id}.lean\nRequired import: `import OMAStatements.{module}` (or the formal-conjectures module for catalog items)\nRequired theorem: `theorem OMA.solution : type_of% @OMA.{module}.main := by ...` (or `theorem OMA.disproof : ¬ (type_of% @OMA.{module}.main) := by ...`)")))
    } else {
        let (red, h) = id.rsplit_once('.').context("invalid reduction leaf ID")?;
        let module = format!("R_{}", sanitize.replace_all(red, "_"));
        Ok((fs::read_to_string(oma.join(format!("reductions/{red}.lean")))?,format!("Target file: proofs/{id}.lean (CLOSES FULL ROOT `{}`!)\nRequired import: `import OMAReductions.{module}`\nRequired theorem: `theorem OMA.solution : OMA.{module}.{h} := by ...`",s(item,"root_id"))))
    }
}
fn tail(s: &str, n: usize) -> String {
    s.chars()
        .rev()
        .take(n)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}
fn replace_staged(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("staged file has no parent")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    temporary.write_all(bytes)?;
    if let Ok(metadata) = fs::metadata(path) {
        temporary.as_file().set_permissions(metadata.permissions())?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}
struct StagingRestore {
    path: PathBuf,
    previous: Option<Vec<u8>>,
    active: bool,
}
impl StagingRestore {
    fn restore(&mut self) -> Result<()> {
        if self.active {
            if let Some(bytes) = &self.previous {
                replace_staged(&self.path, bytes)?;
            } else {
                match fs::remove_file(&self.path) {
                    Ok(()) => {},
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                    Err(e) => return Err(e.into()),
                }
            }
            self.active = false;
        }
        Ok(())
    }
}
impl Drop for StagingRestore {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            eprintln!("Failed to restore staged proof {}: {e:#}", self.path.display());
        }
    }
}
struct VerifyOutcome {
    ok: bool,
    diag: String,
    receipt: Option<u64>,
    seconds: f64,
    exit_code: Option<i32>,
    axioms: Vec<String>,
}

fn verify(
    oma: &Path,
    repo: &str,
    file: &Path,
    live: bool,
    timeout: u64,
) -> Result<VerifyOutcome> {
    let start = Instant::now();
    let limits = LeanLimits::from_env(timeout);
    if live {
        let mut cmd = Command::new(helper("check_and_submit", oma));
        cmd.arg(repo)
            .arg(file)
            .env("OMA_REPO", oma)
            .env("OMA_SUBMIT", "site");
        let r = timed_with_limits(&mut cmd, timeout.max(900), Some(limits))?;
        let out = format!(
            "{}\n{}",
            String::from_utf8_lossy(&r.stdout),
            String::from_utf8_lossy(&r.stderr)
        );
        let receipt = lts_prover::confirmed_receipt(repo, file);
        let axioms = lts_prover::events::extract_axioms(&json!({}), &out);
        return Ok(VerifyOutcome {
            ok: r.status.success() && receipt.is_some(),
            diag: tail(&out, 2500),
            receipt: receipt.and_then(|r| r.0),
            seconds: start.elapsed().as_secs_f64(),
            exit_code: exit_code_of(&r.status),
            axioms,
        });
    }
    anyhow::ensure!(
        !Path::new(repo).is_absolute()
            && !Path::new(repo)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
        "Unsafe repo path"
    );
    anyhow::ensure!(
        Regex::new(r"^proofs/[A-Za-z0-9_.'-]+\.lean$")?.is_match(repo),
        "Expected proofs/*.lean path"
    );
    use fs2::FileExt;
    let stage_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(std::env::temp_dir().join(format!("oma_stage_{}.lock", hash(repo))))?;
    let compiler_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(
            std::env::temp_dir().join(if oma.join(".oma/slots/fc_0").is_dir() {
                "oma_live_slot_0.lock"
            } else {
                "oma_live_check.lock"
            }),
        )?;
    compiler_lock.lock_exclusive()?;
    stage_lock.lock_exclusive()?;
    let staged = oma.join(repo);
    anyhow::ensure!(
        !staged
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink()),
        "Refusing symlink staging path"
    );
    let staged_parent = staged.parent().context("staged proof path has no parent")?;
    fs::create_dir_all(staged_parent)?;
    anyhow::ensure!(
        fs::canonicalize(staged_parent)?.starts_with(fs::canonicalize(oma)?),
        "Staging directory escapes repository"
    );
    let previous = match fs::read(&staged) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("reading preexisting staged proof"),
    };
    let mut restore = StagingRestore {
        path: staged.clone(),
        previous,
        active: true,
    };
    replace_staged(&staged, &fs::read(file)?)?;
    let verdict = std::env::temp_dir().join(format!("harness_verdict_{}.json", std::process::id()));
    let _ = fs::remove_file(&verdict);
    let mut cmd = Command::new("./tools/check.sh");
    cmd.arg(repo).arg(&verdict).current_dir(oma);
    let home = std::env::var("HOME").unwrap_or_default();
    cmd.env(
        "PATH",
        format!(
            "{home}/.elan/bin:{}",
            std::env::var("PATH").unwrap_or_default()
        ),
    );
    let fc = oma.join(".oma/slots/fc_0");
    if fc.is_dir() {
        cmd.env("OMA_FC", fc);
    }
    let result = timed_with_limits(&mut cmd, timeout, Some(limits));
    restore.restore()?;
    let v = read(&verdict).unwrap_or(json!({}));
    let _ = fs::remove_file(verdict);
    match result {
        Ok(r) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&r.stdout),
                String::from_utf8_lossy(&r.stderr)
            );
            let axioms = lts_prover::events::extract_axioms(&v, &combined);
            Ok(VerifyOutcome {
                ok: r.status.success() && s(&v, "verdict") == "accepted",
                diag: format!("{}\n{}", v, tail(&combined, 2000)),
                receipt: None,
                seconds: start.elapsed().as_secs_f64(),
                exit_code: exit_code_of(&r.status),
                axioms,
            })
        }
        Err(e) => Ok(VerifyOutcome {
            ok: false,
            diag: e.to_string(),
            receipt: None,
            seconds: start.elapsed().as_secs_f64(),
            exit_code: Some(124),
            axioms: vec![],
        }),
    }
}
fn problem(
    item: &V,
    cfg: &V,
    oma: &Path,
    proofs: &Path,
    events_path: &Path,
    live: bool,
) -> Result<V> {
    let start = Instant::now();
    let provider = s(cfg, "provider");
    let model = s(cfg, "model");
    let model_slug = cfg["aa_slug"]
        .as_str()
        .filter(|x| !x.is_empty())
        .unwrap_or(model);
    let triage = s(cfg, "triage_model");
    let max = num(cfg, "max_iters", 4.) as u64;
    let cap = num(cfg, "token_cap_per_problem", 35000.) as u64;
    let mut usage = Usage::default();
    let mut tu = Usage::default();
    let mut verdict = "max_iters";
    let mut note = String::new();
    let mut attempts = 0;
    let mut lean = 0.;
    let mut seq = None;
    let mut sha = String::new();
    let mut logged_event = false;
    let (src, header) = statement(oma, item)?;
    let prompt = format!(
        "Problem ID: {} | Liquid Points: {} | Difficulty: {}\n{header}\n\n```lean\n{}\n```",
        s(item, "id"),
        item["liquid_points"],
        item["difficulty"],
        src.chars().take(12000).collect::<String>()
    );
    let mut messages = vec![json!({"role":"user","content":prompt})];
    if !triage.is_empty() {
        let tc = cfg.get("triage_overrides").unwrap_or(cfg);
        match llm(
            cfg["triage_provider"].as_str().unwrap_or(provider),
            triage,
            include_str!("triage_prompt.txt"),
            &messages,
            tc,
            256,
            Some(0.),
        ) {
            Ok((reply, u)) => {
                tu.add(u);
                if reply.to_uppercase().starts_with("BAIL") {
                    verdict = "bailed_triage";
                    note = reply.chars().take(200).collect();
                }
            }
            Err(e) => {
                tu.incomplete = true;
                verdict = "error";
                note = format!("triage_err: {e}").chars().take(200).collect();
            }
        }
    }
    if verdict == "max_iters" {
        let block = Regex::new(r"(?is)```(?:lean4?|lean)?\s*\n(.*?)```")?;
        for it in 1..=max {
            if usage.total() + tu.total() >= cap {
                verdict = "token_cap";
                note = format!("hit token_cap={cap} before iter {it}");
                break;
            }
            attempts = it;
            let iter_start = Instant::now();
            let (reply, u) = llm(
                provider,
                model,
                include_str!("system_prompt.txt"),
                &messages,
                cfg,
                num(cfg, "max_output_tokens", 4096.) as u64,
                cfg["temperature"].as_f64(),
            )?;
            usage.add(u);
            if reply.to_uppercase().starts_with("BAIL:") {
                verdict = "bailed_prover";
                note = reply.chars().take(200).collect();
                break;
            }
            let code = block
                .captures(&reply)
                .map(|c| format!("{}\n", c[1].trim()))
                .or_else(|| {
                    reply
                        .contains("theorem OMA.")
                        .then(|| format!("{}\n", reply.trim()))
                });
            let Some(code) = code else {
                messages.push(json!({"role":"assistant","content":reply}));
                messages.push(json!({"role":"user","content":"No ```lean``` block found. Return ONLY a valid ```lean``` block or `BAIL: <reason>`."}));
                continue;
            };
            // Fast native Rust static lint before invoking Lean/Mathlib compilation.
            let lint_report = lts_prover::lint::lint_lean(&code);
            if !lint_report.ok {
                let lint_diag = lint_report.summary();
                let ev = lts_prover::ProverEvent::now(
                    s(item, "id"),
                    model_slug,
                    u.input + u.write + u.cache,
                    u.output,
                    u.cost(cfg, false),
                    None,
                    vec![],
                    iter_start.elapsed().as_millis() as u64,
                );
                ev.append_to(events_path)?;
                logged_event = true;
                messages.push(json!({"role":"assistant","content":reply}));
                messages.push(json!({"role":"user","content":format!("Static Lean lint rejected attempt {it}/{max} before compilation:\n```\n{lint_diag}\n```\nFix the Lean proof concisely without forbidden constructs (`sorry`, `admit`, `axiom`, `native_decide`, `#eval`, `unsafe`, `implemented_by`), or reply `BAIL: <reason>`.")}));
                continue;
            }
            let file = proofs.join(format!("{}.lean", s(item, "id").replace('/', "_")));
            fs::write(&file, &code)?;
            let outcome = verify(
                oma,
                s(item, "repo_path"),
                &file,
                live,
                num(cfg, "lean_timeout_sec", 240.) as u64,
            )?;
            lean += outcome.seconds;
            let ev = lts_prover::ProverEvent::now(
                s(item, "id"),
                model_slug,
                u.input + u.write + u.cache,
                u.output,
                u.cost(cfg, false),
                outcome.exit_code,
                outcome.axioms,
                iter_start.elapsed().as_millis() as u64,
            );
            ev.append_to(events_path)?;
            logged_event = true;
            if outcome.ok {
                verdict = if live {
                    "receipted"
                } else {
                    "locally_verified"
                };
                seq = outcome.receipt;
                sha = hash(&code)[..16].into();
                note = format!("{verdict} on iter {it}; leaderboard credit not verified");
                break;
            }
            messages.push(json!({"role":"assistant","content":reply}));
            messages.push(json!({"role":"user","content":format!("Lean verification failed on attempt {it}/{max}. Compiler diagnostics:\n```\n{}\n```\nFix the Lean proof concisely, or reply `BAIL: <reason>` if the goal is unprovable/too deep.",tail(&outcome.diag,1800))}));
        }
    }
    if !logged_event {
        let ev = lts_prover::ProverEvent::now(
            s(item, "id"),
            model_slug,
            usage.input + usage.write + usage.cache + tu.input + tu.write + tu.cache,
            usage.output + tu.output,
            usage.cost(cfg, false).zip(tu.cost(cfg, true)).map(|(a, b)| a + b),
            None,
            vec![],
            start.elapsed().as_millis() as u64,
        );
        ev.append_to(events_path)?;
    }
    Ok(
        json!({"problem_id":item["id"],"repo_path":item["repo_path"],"target_type":item["target_type"],"bucket":item["bucket"],"difficulty":item["difficulty"],"utility":item["utility"],"liquid_points_worth":item["liquid_points"],"provider":provider,"model":model,"triage_model":cfg["triage_model"],"verdict":verdict,"liquid_points_earned":0,"credit_verified":false,"estimated_points_if_credited":if verdict=="receipted" || verdict=="locally_verified"{n(item,"liquid_points") as u64}else{0},"receipt_seq":seq,"attempts":attempts,"lean_seconds":round(lean,2),"wall_seconds":round(start.elapsed().as_secs_f64(),2),"usage":usage.value(),"triage_usage":tu.value(),"est_usd":usage.cost(cfg,false).zip(tu.cost(cfg,true)).map(|(a,b)| a+b),"note":note,"proof_sha256":sha}),
    )
}
#[allow(clippy::too_many_arguments)]
pub fn run(
    config: &Path,
    benchmark: &Path,
    oma: &Path,
    runs: &Path,
    offset: usize,
    limit: usize,
    live: bool,
    id: Option<String>,
) -> Result<()> {
    let oma_owned = oma.canonicalize()?;
    let oma = oma_owned.as_path();
    if std::env::var("LTS_SKIP_TOOLCHAIN_CHECK").as_deref() != Ok("1") {
        let pins_path = lts_prover::toolchain::default_pins_path();
        if pins_path.is_file() {
            let pins = lts_prover::toolchain::ToolchainPins::from_file(&pins_path)?;
            let report = lts_prover::toolchain::validate_checkout(oma, &pins)?;
            eprintln!(
                "Verified Lean toolchain pin {} (mathlib {}) in {}",
                report.observed_lean_toolchain,
                report.observed_mathlib_rev,
                report.checkout_dir.display()
            );
        }
    }
    let cfg = read(config)?;
    let fallback_name = config
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("run");
    let id = id.unwrap_or_else(|| {
        format!(
            "{}_{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
            cfg["name"].as_str().unwrap_or(fallback_name)
        )
    });
    let dir = runs.join(&id);
    let proofs = dir.join("proofs");
    fs::create_dir_all(&proofs)?;
    let proofs = proofs.canonicalize()?;
    let events_path = dir.join("events.jsonl");
    let mut saved = cfg.clone();
    saved["benchmark"] = json!(benchmark);
    saved["live_submit"] = json!(live);
    saved["run_id"] = json!(id);
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&saved)?,
    )?;
    let items: Vec<_> = lines(benchmark)?
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect();
    let mut pts = 0.;
    let mut tokens = 0.;
    let mut usd = Some(0.);
    for (idx, item) in items.iter().enumerate() {
        let res = problem(item, &cfg, oma, &proofs, &events_path, live)?;
        lafto_protocol::storage::append_jsonl_synced(&dir.join("trials.jsonl"), &res.to_string())?;
        let sum_obj = |v: &V| -> f64 {
            v.as_object()
                .map(|m| m.values().filter_map(V::as_f64).sum())
                .unwrap_or(0.)
        };
        let tok = sum_obj(&res["usage"]) + sum_obj(&res["triage_usage"]);
        pts += n(&res, "liquid_points_earned");
        tokens += tok;
        let cost = res["est_usd"].as_f64();
        usd = usd.zip(cost).map(|(sum, current)| sum + current);
        let display = |v: Option<f64>| v.map_or_else(|| "N/A".into(), |x| format!("${x:.6}"));
        println!("[{}/{}] {:32} verdict={:13} pts=+{:3} tok={:6} usd={} | CUM pts={} ({:.1} pts/1M tok, {})",idx+1,items.len(),s(&res,"problem_id"),s(&res,"verdict"),n(&res,"liquid_points_earned") as i64,tok as u64,display(cost),pts as i64,ratio(pts,tokens,1e6),display(usd));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lean_limits_from_values() {
        let defaults = LeanLimits::from_values(None, None, 240);
        assert_eq!(
            defaults.max_mem_bytes,
            Some(DEFAULT_LEAN_MAX_MEM_MIB * 1024 * 1024)
        );
        assert_eq!(defaults.max_cpu_secs, Some(240));

        let custom = LeanLimits::from_values(Some("4096"), Some("90"), 240);
        assert_eq!(custom.max_mem_bytes, Some(4096 * 1024 * 1024));
        assert_eq!(custom.max_cpu_secs, Some(90));

        let disabled = LeanLimits::from_values(Some("0"), Some("0"), 240);
        assert_eq!(disabled.max_mem_bytes, None);
        assert_eq!(disabled.max_cpu_secs, None);
    }

    #[cfg(unix)]
    #[test]
    fn timed_with_limits_runs_and_enforces_rlimits_and_timeout() {
        let lim = LeanLimits {
            max_mem_bytes: Some(8 * 1024 * 1024 * 1024),
            max_cpu_secs: Some(30),
        };
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "ulimit -t"]);
        let out = timed_with_limits(&mut cmd, 10, Some(lim)).expect("ulimit check runs");
        assert!(out.status.success());
        let reported = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        assert_eq!(reported, "30");

        let mut slow = Command::new("/bin/sleep");
        slow.arg("5");
        let err = timed_with_limits(&mut slow, 1, None).expect_err("should time out");
        assert!(err.to_string().contains("timed out"));
    }
}
