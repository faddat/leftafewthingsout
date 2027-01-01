//! Loopback-only authenticated control of one fixed user service. No shell.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
const UNIT: &str = "lts-jacob-worker.service";
const ADDRESS: &str = "127.0.0.1:7461";
const MAX_REQUEST: usize = 96;
#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
    fn kill(pid: i32, sig: i32) -> i32;
}
fn reject(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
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
    if !m.is_file()
        || m.mode() & 0o7777 != 0o600
        || m.uid() != unsafe { geteuid() }
        || m.nlink() != 1
    {
        return Err(reject(
            "token must be a private regular 0600 file owned by this user with one link",
        ));
    }
    let mut b = vec![];
    file.take(66).read_to_end(&mut b)?;
    if b.len() == 65 && b[64] == b'\n' {
        b.pop();
    }
    if b.len() != 64 || !b.iter().all(u8::is_ascii_hexdigit) {
        return Err(reject(
            "token must contain exactly 64 hexadecimal characters",
        ));
    }
    let mut token = [0; 64];
    token.copy_from_slice(&b);
    Ok(token)
}
#[cfg(not(unix))]
fn private_token(_: &Path) -> io::Result<[u8; 64]> {
    Err(reject("Linux required"))
}
fn same_token(candidate: &[u8], token: &[u8; 64]) -> bool {
    if candidate.len() != 64 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..64 {
        diff |= candidate[i] ^ token[i];
    }
    diff == 0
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
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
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
                unsafe {
                    kill(-(child.id() as i32), 9);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
        if start.elapsed() > Duration::from_secs(15) {
            #[cfg(unix)]
            unsafe {
                kill(-(child.id() as i32), 9);
            }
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
    unsafe {
        kill(-(child.id() as i32), 9);
    }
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
fn progress(path: &Path) -> String {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x20000);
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
fn handle(
    mut stream: TcpStream,
    token: &[u8; 64],
    lease: &Path,
    gate: &std::sync::Mutex<()>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut request = Vec::with_capacity(MAX_REQUEST);
    loop {
        if request.len() >= MAX_REQUEST || Instant::now() > deadline {
            stream.write_all(b"ERR request-limit\n")?;
            return Ok(());
        }
        let mut byte = [0];
        if stream.read(&mut byte)? == 0 {
            return Ok(());
        }
        if byte[0] == b'\n' {
            break;
        }
        request.push(byte[0]);
    }
    if request.len() < 66 || request[64] != b' ' || !same_token(&request[..64], token) {
        stream.write_all(b"ERR unauthorized\n")?;
        return Ok(());
    }
    let action = match &request[65..] {
        b"status" => "status",
        b"start" => "start",
        b"stop" => "stop",
        b"restart" => "restart",
        _ => {
            stream.write_all(b"ERR invalid-action\n")?;
            return Ok(());
        }
    };
    let Ok(_guard) = gate.try_lock() else {
        stream.write_all(b"ERR busy\n")?;
        return Ok(());
    };
    match systemctl(action) {
        Ok((true, state)) => {
            if action == "status" {
                writeln!(stream, "OK state={state} progress={}", progress(lease))?;
            } else {
                writeln!(stream, "OK action={action}")?;
            }
        }
        Ok((false, _)) => stream.write_all(b"ERR systemctl-failed\n")?,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            stream.write_all(b"ERR timeout operation-may-still-be-pending\n")?
        }
        Err(_) => stream.write_all(b"ERR systemctl-unavailable\n")?,
    }
    Ok(())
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
    let token = Arc::new(private_token(&path)?);
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| reject("HOME unset"))?);
    if !home.is_absolute() {
        return Err(reject("HOME must be absolute"));
    }
    let lease = Arc::new(home.join(".local/share/lts-jacob/state/lease.json"));
    let listener = TcpListener::bind(ADDRESS)?;
    let count = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(std::sync::Mutex::new(()));
    eprintln!("worker control listening on {ADDRESS}");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if count.fetch_add(1, Ordering::AcqRel) >= 16 {
            count.fetch_sub(1, Ordering::AcqRel);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            let _ = stream.write_all(b"ERR busy\n");
            continue;
        }
        let (token, lease, count, gate) =
            (token.clone(), lease.clone(), count.clone(), gate.clone());
        thread::spawn(move || {
            struct Count(Arc<AtomicUsize>);
            impl Drop for Count {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _count = Count(count);
            let _ = handle(stream, &token, &lease, &gate);
        });
    }
    Ok(())
}
