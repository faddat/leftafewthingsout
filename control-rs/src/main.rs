//! Loopback-only authenticated control of one fixed user service. No shell.
#![deny(clippy::unwrap_used, clippy::expect_used)]

use lafto_protocol::security::ct_eq;
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const UNIT: &str = "lts-jacob-worker.service";
const ADDRESS: &str = "127.0.0.1:7461";
const MAX_REQUEST: usize = 256;
const MAX_CLOCK_SKEW_SECS: u64 = 30;
const REPLAY_WINDOW_CAPACITY: usize = 4096;
const MIN_NONCE_HEX_LEN: usize = 16;
const MAX_NONCE_HEX_LEN: usize = 64;
const PREV_TOKEN_ENV: &str = "LTS_CONTROL_PREV_TOKEN";

// SAFETY: Standard POSIX libc functions `geteuid` and `kill` with exact C ABI signatures.
#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
    fn kill(pid: i32, sig: i32) -> i32;
}

fn reject(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

struct ZeroizingBytes(Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

struct ControlTokens {
    current: [u8; 64],
    previous: Option<[u8; 64]>,
}

impl Drop for ControlTokens {
    fn drop(&mut self) {
        self.current.fill(0);
        if let Some(prev) = &mut self.previous {
            prev.fill(0);
        }
    }
}

impl ControlTokens {
    fn new(current: [u8; 64], previous: Option<[u8; 64]>) -> Self {
        Self { current, previous }
    }

    fn verify(&self, candidate: &[u8]) -> bool {
        let cur_ok = ct_eq(candidate, &self.current);
        let prev_ok = match &self.previous {
            Some(prev) => ct_eq(candidate, prev),
            None => false,
        };
        cur_ok | prev_ok
    }
}

fn validate_token_bytes(raw: &[u8]) -> io::Result<[u8; 64]> {
    let trimmed = if raw.len() == 65 && raw[64] == b'\n' {
        &raw[..64]
    } else {
        raw
    };
    if trimmed.len() != 64 || !trimmed.iter().all(u8::is_ascii_hexdigit) {
        return Err(reject(
            "token must contain exactly 64 hexadecimal characters",
        ));
    }
    let mut token = [0u8; 64];
    token.copy_from_slice(trimmed);
    Ok(token)
}

#[cfg(unix)]
fn private_token(path: &Path) -> io::Result<[u8; 64]> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    if !path.is_absolute() {
        return Err(reject("token path must be absolute"));
    }
    let mut parent = PathBuf::new();
    for part in path.components() {
        if matches!(part, std::path::Component::ParentDir) {
            return Err(reject("parent traversal in token path"));
        }
        parent.push(part);
        if fs::symlink_metadata(&parent)?.file_type().is_symlink() {
            return Err(reject("symlinks are forbidden in token path"));
        }
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    options.custom_flags(0x20000); // O_NOFOLLOW
    #[cfg(target_os = "macos")]
    options.custom_flags(0x100); // O_NOFOLLOW
    let file = options.open(path)?;
    let m = file.metadata()?;
    // SAFETY: `geteuid()` is a thread-safe POSIX syscall with no preconditions and always succeeds.
    let euid = unsafe { geteuid() };
    if !m.is_file() || m.mode() & 0o7777 != 0o600 || m.uid() != euid || m.nlink() != 1 {
        return Err(reject(
            "token must be a private regular 0600 file owned by this user with one link",
        ));
    }
    let mut raw = ZeroizingBytes(Vec::with_capacity(66));
    file.take(66).read_to_end(&mut raw.0)?;
    validate_token_bytes(&raw.0)
}

#[cfg(not(unix))]
fn private_token(_: &Path) -> io::Result<[u8; 64]> {
    Err(reject("Linux required"))
}

fn load_tokens(primary: &Path, previous: Option<&Path>) -> io::Result<ControlTokens> {
    let current = private_token(primary)?;
    let prev = match previous {
        Some(path) => Some(private_token(path)?),
        None => None,
    };
    Ok(ControlTokens::new(current, prev))
}

#[derive(Debug, PartialEq, Eq)]
struct ReplayParams {
    ts: u64,
    nonce: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedRequest<'a> {
    action: &'a str,
    replay: Option<ReplayParams>,
}

#[derive(Debug, PartialEq, Eq)]
enum ParseError {
    Unauthorized,
    InvalidAction,
    InvalidReplay,
}

fn parse_request<'a>(
    request: &'a [u8],
    tokens: &ControlTokens,
) -> Result<ParsedRequest<'a>, ParseError> {
    if request.len() < 66 || request[64] != b' ' || !tokens.verify(&request[..64]) {
        return Err(ParseError::Unauthorized);
    }
    let Ok(body) = std::str::from_utf8(&request[65..]) else {
        return Err(ParseError::InvalidAction);
    };
    let mut parts = body.split(' ');
    let action = match parts.next() {
        Some("status") => "status",
        Some("start") => "start",
        Some("stop") => "stop",
        Some("restart") => "restart",
        _ => return Err(ParseError::InvalidAction),
    };
    let Some(ts_field) = parts.next() else {
        return Ok(ParsedRequest {
            action,
            replay: None,
        });
    };
    let Some(nonce_field) = parts.next() else {
        return Err(ParseError::InvalidReplay);
    };
    if parts.next().is_some() {
        return Err(ParseError::InvalidReplay);
    }
    let Some(ts_raw) = ts_field.strip_prefix("ts=") else {
        return Err(ParseError::InvalidReplay);
    };
    if ts_raw.is_empty() || !ts_raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseError::InvalidReplay);
    }
    let Ok(ts) = ts_raw.parse::<u64>() else {
        return Err(ParseError::InvalidReplay);
    };
    let Some(nonce_raw) = nonce_field.strip_prefix("nonce=") else {
        return Err(ParseError::InvalidReplay);
    };
    if !(MIN_NONCE_HEX_LEN..=MAX_NONCE_HEX_LEN).contains(&nonce_raw.len())
        || !nonce_raw.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(ParseError::InvalidReplay);
    }
    Ok(ParsedRequest {
        action,
        replay: Some(ReplayParams {
            ts,
            nonce: nonce_raw.to_ascii_lowercase(),
        }),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum ReplayError {
    StaleTimestamp,
    DuplicateNonce,
}

struct ReplayGuard {
    capacity: usize,
    max_skew_secs: u64,
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl ReplayGuard {
    fn new(capacity: usize, max_skew_secs: u64) -> Self {
        Self {
            capacity,
            max_skew_secs,
            order: VecDeque::with_capacity(capacity.min(256)),
            seen: HashSet::with_capacity(capacity.min(256)),
        }
    }

    fn check_and_record(&mut self, ts: u64, nonce: &str, now_secs: u64) -> Result<(), ReplayError> {
        if now_secs.abs_diff(ts) > self.max_skew_secs {
            return Err(ReplayError::StaleTimestamp);
        }
        let normalized = nonce.to_ascii_lowercase();
        if self.seen.contains(&normalized) {
            return Err(ReplayError::DuplicateNonce);
        }
        if self.capacity > 0 {
            if self.order.len() >= self.capacity {
                if let Some(evicted) = self.order.pop_front() {
                    self.seen.remove(&evicted);
                }
            }
            self.seen.insert(normalized.clone());
            self.order.push_back(normalized);
        }
        Ok(())
    }
}

fn current_unix_secs() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| reject("clock before epoch"))
}

struct Capture {
    file: File,
    path: PathBuf,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn capture() -> io::Result<Capture> {
    static ID: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| reject("clock before epoch"))?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "lts-control-{}-{stamp}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok(Capture { file, path }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(reject("capture allocation failed"))
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pgid) = i32::try_from(pid) {
        if pgid > 1 {
            // SAFETY: `child` was spawned with `process_group(0)`, making `pgid` the leader of
            // its own process group. Guarding `pgid > 1` guarantees `-pgid < -1`, so POSIX
            // `kill(-pgid, SIGKILL)` signals only that child process group.
            unsafe {
                kill(-pgid, 9);
            }
        }
    }
}

fn systemctl(action: &str) -> io::Result<(bool, String)> {
    let mut output = capture()?;
    let mut cmd = Command::new("/usr/bin/systemctl");
    cmd.arg("--user").arg("--no-pager");
    match action {
        "status" => {
            cmd.args(["show", "--property=ActiveState", "--value", UNIT]);
        }
        "start" => {
            cmd.args(["start", UNIT]);
        }
        "stop" => {
            cmd.args(["stop", UNIT]);
        }
        "restart" => {
            cmd.args(["restart", UNIT]);
        }
        _ => return Err(reject("invalid action")),
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(output.file.try_clone()?))
        .stderr(Stdio::null())
        .env("SYSTEMD_PAGER", "")
        .env("SYSTEMD_COLORS", "0");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                #[cfg(unix)]
                kill_process_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
        if start.elapsed() > Duration::from_secs(15) {
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "systemctl timed out; operation may still be pending in systemd",
            ));
        }
        thread::sleep(Duration::from_millis(50));
    };
    #[cfg(unix)]
    kill_process_group(child.id());
    output.file.seek(SeekFrom::Start(0))?;
    let mut b = String::new();
    (&mut output.file).take(256).read_to_string(&mut b)?;
    let state = match b.trim() {
        "active" | "inactive" | "failed" | "activating" | "deactivating" | "reloading"
        | "refreshing" | "maintenance" => b.trim().to_owned(),
        _ => "unknown".into(),
    };
    Ok((status.success(), state))
}

fn extract_progress_fields(text: &str) -> String {
    let mut fields = vec![];
    // Deliberately expose only literal nonnegative integer fields, never arbitrary JSON strings.
    for key in [
        "start",
        "end",
        "next",
        "cursor",
        "f",
        "next_f",
        "start_f",
        "end_f",
        "range_start",
        "range_end",
        "checked",
        "completed",
        "processed",
        "lease_start",
        "lease_end",
    ] {
        let needle = format!("\"{key}\"");
        let Some((_, rest)) = text.split_once(&needle) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start();
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 20 {
            continue;
        }
        let suffix = rest[digits..].trim_start();
        if !suffix.starts_with([',', '}']) {
            continue;
        }
        if let Ok(value) = rest[..digits].parse::<u64>() {
            fields.push(format!("{key}={value}"));
        }
    }
    if fields.is_empty() {
        "unavailable".into()
    } else {
        fields.join(",")
    }
}

fn progress(path: &Path) -> String {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x20000);
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x100);
    }
    let Ok(file) = options.open(path) else {
        return "unavailable".into();
    };
    let Ok(m) = file.metadata() else {
        return "unavailable".into();
    };
    if !m.is_file() || m.len() > 65536 {
        return "unavailable".into();
    }
    let mut text = String::new();
    if file.take(65537).read_to_string(&mut text).is_err() {
        return "unavailable".into();
    }
    extract_progress_fields(&text)
}

fn handle_stream<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    tokens: &ControlTokens,
    replay: &Mutex<ReplayGuard>,
    lease: &Path,
    gate: &Mutex<()>,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut request = ZeroizingBytes(Vec::with_capacity(MAX_REQUEST));
    loop {
        if request.0.len() >= MAX_REQUEST || Instant::now() > deadline {
            writer.write_all(b"ERR request-limit\n")?;
            return Ok(());
        }
        let mut byte = [0];
        if reader.read(&mut byte)? == 0 {
            return Ok(());
        }
        if byte[0] == b'\n' {
            break;
        }
        request.0.push(byte[0]);
    }
    let parsed = match parse_request(&request.0, tokens) {
        Ok(parsed) => parsed,
        Err(ParseError::Unauthorized) => {
            writer.write_all(b"ERR unauthorized\n")?;
            return Ok(());
        }
        Err(ParseError::InvalidAction) => {
            writer.write_all(b"ERR invalid-action\n")?;
            return Ok(());
        }
        Err(ParseError::InvalidReplay) => {
            writer.write_all(b"ERR invalid-replay\n")?;
            return Ok(());
        }
    };
    if let Some(params) = &parsed.replay {
        let Ok(now_secs) = current_unix_secs() else {
            writer.write_all(b"ERR clock-unavailable\n")?;
            return Ok(());
        };
        let mut guard = match replay.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.check_and_record(params.ts, &params.nonce, now_secs) {
            Ok(()) => {}
            Err(ReplayError::StaleTimestamp) => {
                writer.write_all(b"ERR stale-timestamp\n")?;
                return Ok(());
            }
            Err(ReplayError::DuplicateNonce) => {
                writer.write_all(b"ERR replay-nonce\n")?;
                return Ok(());
            }
        }
    }
    let Ok(_guard) = gate.try_lock() else {
        writer.write_all(b"ERR busy\n")?;
        return Ok(());
    };
    let action = parsed.action;
    match systemctl(action) {
        Ok((true, state)) => {
            if action == "status" {
                writeln!(writer, "OK state={state} progress={}", progress(lease))?;
            } else {
                writeln!(writer, "OK action={action}")?;
            }
        }
        Ok((false, _)) => writer.write_all(b"ERR systemctl-failed\n")?,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            writer.write_all(b"ERR timeout operation-may-still-be-pending\n")?
        }
        Err(_) => writer.write_all(b"ERR systemctl-unavailable\n")?,
    }
    Ok(())
}

fn handle(
    stream: TcpStream,
    tokens: &ControlTokens,
    replay: &Mutex<ReplayGuard>,
    lease: &Path,
    gate: &Mutex<()>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = &stream;
    let mut writer = &stream;
    handle_stream(&mut reader, &mut writer, tokens, replay, lease, gate)
}

fn main() -> io::Result<()> {
    if !cfg!(target_os = "linux") {
        return Err(reject("this service is Linux-only"));
    }
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or_else(|| reject("usage: lts-worker-control /absolute/path/to/0600-token"))?,
    );
    if args.next().is_some() {
        return Err(reject("unexpected arguments"));
    }
    let prev_path = std::env::var_os(PREV_TOKEN_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let tokens = Arc::new(load_tokens(&path, prev_path.as_deref())?);
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| reject("HOME unset"))?);
    if !home.is_absolute() {
        return Err(reject("HOME must be absolute"));
    }
    let lease = Arc::new(home.join(".local/share/lts-jacob/state/lease.json"));
    let listener = TcpListener::bind(ADDRESS)?;
    let count = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Mutex::new(()));
    let replay = Arc::new(Mutex::new(ReplayGuard::new(
        REPLAY_WINDOW_CAPACITY,
        MAX_CLOCK_SKEW_SECS,
    )));
    eprintln!("worker control listening on {ADDRESS}");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if count.fetch_add(1, Ordering::AcqRel) >= 16 {
            count.fetch_sub(1, Ordering::AcqRel);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            let _ = stream.write_all(b"ERR busy\n");
            continue;
        }
        let (tokens, replay, lease, count, gate) = (
            tokens.clone(),
            replay.clone(),
            lease.clone(),
            count.clone(),
            gate.clone(),
        );
        thread::spawn(move || {
            struct Count(Arc<AtomicUsize>);
            impl Drop for Count {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _count = Count(count);
            let _ = handle(stream, &tokens, &replay, &lease, &gate);
        });
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    const TOKEN_A: &[u8; 64] = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const TOKEN_B: &[u8; 64] = b"fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let base = fs::canonicalize(std::env::temp_dir()).unwrap();
            let dir = base.join(format!(
                "lts-control-test-{label}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self { path: dir }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[cfg(unix)]
    fn write_token_file(path: &Path, content: &[u8], mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn validate_token_bytes_accepts_64_hex_with_optional_lf() {
        assert_eq!(validate_token_bytes(TOKEN_A).unwrap(), *TOKEN_A);
        let mut with_lf = TOKEN_A.to_vec();
        with_lf.push(b'\n');
        assert_eq!(validate_token_bytes(&with_lf).unwrap(), *TOKEN_A);
    }

    #[test]
    fn validate_token_bytes_rejects_malformed_inputs() {
        assert!(validate_token_bytes(b"").is_err());
        assert!(validate_token_bytes(&TOKEN_A[..63]).is_err());
        let mut too_long = TOKEN_A.to_vec();
        too_long.push(b'0');
        assert!(validate_token_bytes(&too_long).is_err());
        let mut with_crlf = TOKEN_A.to_vec();
        with_crlf.extend_from_slice(b"\r\n");
        assert!(validate_token_bytes(&with_crlf).is_err());
        let mut non_hex = *TOKEN_A;
        non_hex[10] = b'g';
        assert!(validate_token_bytes(&non_hex).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_token_enforces_mode_symlink_hardlink_and_path_rules() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("token");
        let good = tmp.path.join("token.hex");
        let mut body = TOKEN_A.to_vec();
        body.push(b'\n');
        write_token_file(&good, &body, 0o600);
        assert_eq!(private_token(&good).unwrap(), *TOKEN_A);

        // Wrong permissions
        let loose = tmp.path.join("loose.hex");
        write_token_file(&loose, TOKEN_A, 0o644);
        assert!(private_token(&loose).is_err());

        // Final symlink
        let link = tmp.path.join("link.hex");
        symlink(&good, &link).unwrap();
        assert!(private_token(&link).is_err());

        // Hard link (nlink == 2)
        let hard_a = tmp.path.join("hard_a.hex");
        let hard_b = tmp.path.join("hard_b.hex");
        write_token_file(&hard_a, TOKEN_A, 0o600);
        fs::hard_link(&hard_a, &hard_b).unwrap();
        assert!(private_token(&hard_a).is_err());

        // Relative path and parent traversal
        assert!(private_token(Path::new("relative/token.hex")).is_err());
        let traversal = tmp.path.join("..").join(
            tmp.path
                .file_name()
                .unwrap(),
        )
        .join("token.hex");
        assert!(private_token(&traversal).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn load_tokens_supports_optional_previous_token_for_rotation() {
        let tmp = TempDir::new("rotation");
        let cur = tmp.path.join("cur.hex");
        let prev = tmp.path.join("prev.hex");
        write_token_file(&cur, TOKEN_A, 0o600);
        write_token_file(&prev, TOKEN_B, 0o600);

        let single = load_tokens(&cur, None).unwrap();
        assert!(single.verify(TOKEN_A));
        assert!(!single.verify(TOKEN_B));

        let rotated = load_tokens(&cur, Some(&prev)).unwrap();
        assert!(rotated.verify(TOKEN_A));
        assert!(rotated.verify(TOKEN_B));

        let bad_prev = tmp.path.join("missing.hex");
        assert!(load_tokens(&cur, Some(&bad_prev)).is_err());
    }

    #[test]
    fn control_tokens_constant_time_match() {
        let tokens = ControlTokens::new(*TOKEN_A, Some(*TOKEN_B));
        assert!(tokens.verify(TOKEN_A));
        assert!(tokens.verify(TOKEN_B));

        // Differ at first, middle, last byte
        for idx in [0usize, 31, 63] {
            let mut mutated = *TOKEN_A;
            mutated[idx] = if mutated[idx] == b'0' { b'1' } else { b'0' };
            assert!(!tokens.verify(&mutated));
        }

        // Wrong length and uppercase variant must fail exact constant-time match
        assert!(!tokens.verify(&TOKEN_A[..63]));
        let upper: Vec<u8> = TOKEN_A.iter().map(u8::to_ascii_uppercase).collect();
        assert!(!tokens.verify(&upper));
    }

    #[test]
    fn parse_request_supports_legacy_and_replay_formats() {
        let tokens = ControlTokens::new(*TOKEN_A, Some(*TOKEN_B));

        for action in ["status", "start", "stop", "restart"] {
            let legacy = format!("{} {action}", std::str::from_utf8(TOKEN_A).unwrap());
            let parsed = parse_request(legacy.as_bytes(), &tokens).unwrap();
            assert_eq!(parsed.action, action);
            assert_eq!(parsed.replay, None);
        }

        // Replay-protected request with previous rotation token and mixed-case nonce
        let req = format!(
            "{} restart ts=1700000000 nonce=0123456789ABCDEF0123456789abcdef",
            std::str::from_utf8(TOKEN_B).unwrap()
        );
        let parsed = parse_request(req.as_bytes(), &tokens).unwrap();
        assert_eq!(parsed.action, "restart");
        assert_eq!(
            parsed.replay,
            Some(ReplayParams {
                ts: 1_700_000_000,
                nonce: "0123456789abcdef0123456789abcdef".to_string(),
            })
        );

        // Unauthorized token
        let wrong_tok = format!("{} status", "a".repeat(64));
        assert_eq!(
            parse_request(wrong_tok.as_bytes(), &tokens),
            Err(ParseError::Unauthorized)
        );

        // Invalid action
        let bad_action = format!("{} reload", std::str::from_utf8(TOKEN_A).unwrap());
        assert_eq!(
            parse_request(bad_action.as_bytes(), &tokens),
            Err(ParseError::InvalidAction)
        );

        // Partial / malformed replay parameters
        let only_ts = format!(
            "{} status ts=1700000000",
            std::str::from_utf8(TOKEN_A).unwrap()
        );
        assert_eq!(
            parse_request(only_ts.as_bytes(), &tokens),
            Err(ParseError::InvalidReplay)
        );

        let short_nonce = format!(
            "{} status ts=1700000000 nonce=abcd",
            std::str::from_utf8(TOKEN_A).unwrap()
        );
        assert_eq!(
            parse_request(short_nonce.as_bytes(), &tokens),
            Err(ParseError::InvalidReplay)
        );

        let non_hex_nonce = format!(
            "{} status ts=1700000000 nonce=zzzzzzzzzzzzzzzz",
            std::str::from_utf8(TOKEN_A).unwrap()
        );
        assert_eq!(
            parse_request(non_hex_nonce.as_bytes(), &tokens),
            Err(ParseError::InvalidReplay)
        );

        let bad_ts = format!(
            "{} status ts=-10 nonce=0123456789abcdef",
            std::str::from_utf8(TOKEN_A).unwrap()
        );
        assert_eq!(
            parse_request(bad_ts.as_bytes(), &tokens),
            Err(ParseError::InvalidReplay)
        );

        let extra_arg = format!(
            "{} status ts=1700000000 nonce=0123456789abcdef extra=1",
            std::str::from_utf8(TOKEN_A).unwrap()
        );
        assert_eq!(
            parse_request(extra_arg.as_bytes(), &tokens),
            Err(ParseError::InvalidReplay)
        );
    }

    #[test]
    fn replay_guard_rejects_stale_timestamps_and_duplicate_nonces() {
        let mut guard = ReplayGuard::new(3, MAX_CLOCK_SKEW_SECS);
        let now = 1_700_000_100;

        // Boundary skew ±30s accepted
        assert_eq!(
            guard.check_and_record(now - 30, "0000000000000001", now),
            Ok(())
        );
        assert_eq!(
            guard.check_and_record(now + 30, "0000000000000002", now),
            Ok(())
        );

        // >30s past or future rejected
        assert_eq!(
            guard.check_and_record(now - 31, "0000000000000099", now),
            Err(ReplayError::StaleTimestamp)
        );
        assert_eq!(
            guard.check_and_record(now + 31, "0000000000000098", now),
            Err(ReplayError::StaleTimestamp)
        );

        // Duplicate nonce rejected (including uppercase hex variant)
        assert_eq!(
            guard.check_and_record(now, "0000000000000001", now),
            Err(ReplayError::DuplicateNonce)
        );
        assert_eq!(
            guard.check_and_record(now, "00000000000000aa", now),
            Ok(())
        );
        assert_eq!(
            guard.check_and_record(now, "00000000000000AA", now),
            Err(ReplayError::DuplicateNonce)
        );

        // Window capacity is 3; inserting a 4th evicts the oldest ("0000000000000001")
        assert_eq!(
            guard.check_and_record(now, "0000000000000004", now),
            Ok(())
        );
        assert_eq!(guard.order.len(), 3);
        assert_eq!(guard.seen.len(), 3);
        // Oldest nonce was evicted from the bounded window
        assert_eq!(
            guard.check_and_record(now, "0000000000000001", now),
            Ok(())
        );
    }

    #[test]
    fn progress_extracts_only_allowlisted_nonnegative_integers() {
        let json = r#"{
            "secret": "do-not-leak",
            "start": 100,
            "end": 500,
            "next": "not-an-int",
            "cursor": -5,
            "f": 12.34,
            "checked": 42,
            "completed": 999999999999999999999999,
            "processed": 7,
            "lease_start": 10,
            "lease_end": 20,
            "unknown_num": 12345
        }"#;
        assert_eq!(
            extract_progress_fields(json),
            "start=100,end=500,checked=42,processed=7,lease_start=10,lease_end=20"
        );
        assert_eq!(extract_progress_fields(r#"{"start":"100"}"#), "unavailable");
        assert_eq!(extract_progress_fields(r#"{}"#), "unavailable");

        let tmp = TempDir::new("progress");
        let lease_file = tmp.path.join("lease.json");
        fs::write(&lease_file, r#"{"range_start": 1, "range_end": 99}"#).unwrap();
        assert_eq!(progress(&lease_file), "range_start=1,range_end=99");

        // Missing file -> unavailable
        assert_eq!(progress(&tmp.path.join("missing.json")), "unavailable");

        // Oversized (>64 KiB) file -> unavailable
        let huge = tmp.path.join("huge.json");
        let mut oversized = String::from(r#"{"start": 1, "pad": ""#);
        oversized.push_str(&"x".repeat(70_000));
        oversized.push_str(r#""}"#);
        fs::write(&huge, oversized).unwrap();
        assert_eq!(progress(&huge), "unavailable");
    }

    #[test]
    fn handle_stream_enforces_auth_replay_rotation_and_backwards_compat() {
        let tokens = ControlTokens::new(*TOKEN_A, Some(*TOKEN_B));
        let replay = Mutex::new(ReplayGuard::new(16, MAX_CLOCK_SKEW_SECS));
        let gate = Mutex::new(());
        let lease = PathBuf::from("/nonexistent/lease.json");

        // Hold gate so authorized requests stop deterministically at `ERR busy` without
        // invoking `/usr/bin/systemctl`.
        let _held_gate = gate.lock().unwrap();

        let send_one = |payload: &[u8]| -> String {
            let mut reader = io::Cursor::new(payload);
            let mut writer = Vec::new();
            handle_stream(&mut reader, &mut writer, &tokens, &replay, &lease, &gate).unwrap();
            String::from_utf8(writer).unwrap()
        };

        let tok_a = std::str::from_utf8(TOKEN_A).unwrap();
        let tok_b = std::str::from_utf8(TOKEN_B).unwrap();
        let now = current_unix_secs().unwrap();

        // Unauthorized
        assert_eq!(send_one(b"badtoken status\n"), "ERR unauthorized\n");

        // Request exceeding MAX_REQUEST
        let oversized = format!("{tok_a} status {}\n", "x".repeat(MAX_REQUEST));
        assert_eq!(send_one(oversized.as_bytes()), "ERR request-limit\n");

        // Invalid action & malformed replay
        assert_eq!(
            send_one(format!("{tok_a} bogus\n").as_bytes()),
            "ERR invalid-action\n"
        );
        assert_eq!(
            send_one(format!("{tok_a} status ts={now}\n").as_bytes()),
            "ERR invalid-replay\n"
        );

        // Stale timestamp rejected
        let stale = format!(
            "{tok_a} status ts={} nonce=0123456789abcdef0123456789abcdef\n",
            now - 60
        );
        assert_eq!(send_one(stale.as_bytes()), "ERR stale-timestamp\n");

        // Fresh replay-protected request passes auth + replay check and hits gate -> ERR busy
        let fresh = format!("{tok_a} status ts={now} nonce=0123456789abcdef0123456789abcdef\n");
        assert_eq!(send_one(fresh.as_bytes()), "ERR busy\n");

        // Replaying the exact same nonce is rejected before gate
        assert_eq!(send_one(fresh.as_bytes()), "ERR replay-nonce\n");

        // Backwards-compatible legacy request with previous rotation token still passes auth
        let legacy_prev = format!("{tok_b} status\n");
        assert_eq!(send_one(legacy_prev.as_bytes()), "ERR busy\n");
    }
}
