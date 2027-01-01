//! Sends a single authorized operation through an existing loopback Iroh tunnel.
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::{Duration, Instant},
};
const LIMIT: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(unix)]
fn read_token(path: &Path) -> io::Result<Vec<u8>> {
    // Linux O_NOFOLLOW and Darwin O_NOFOLLOW; unsupported Unix targets fail below.
    #[cfg(target_os = "linux")]
    const NOFOLLOW: i32 = 0x20000;
    #[cfg(target_os = "macos")]
    const NOFOLLOW: i32 = 0x100;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    compile_error!("control client supports Linux and macOS only");
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let before = fs::symlink_metadata(path)?;
    let valid = |m: &fs::Metadata| {
        m.file_type().is_file()
            && m.mode() & 0o7777 == 0o600
            && m.uid() == unsafe { geteuid() }
            && m.nlink() == 1
    };
    if !valid(&before) {
        return Err(io::Error::other(
            "token must be an owned regular file with mode 0600 and one link",
        ));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW)
        .open(path)?;
    let opened = file.metadata()?;
    if !valid(&opened) || opened.dev() != before.dev() || opened.ino() != before.ino() {
        return Err(io::Error::other("token file changed or is not private"));
    }
    let mut token = Vec::new();
    Read::by_ref(&mut file).take(66).read_to_end(&mut token)?;
    if token.len() == 65 && token.last() == Some(&b'\n') {
        token.pop();
    }
    if token.len() != 64 || !token.iter().all(u8::is_ascii_hexdigit) {
        return Err(io::Error::other(
            "token must contain exactly 64 hexadecimal characters, optionally followed by LF",
        ));
    }
    Ok(token)
}
#[cfg(not(unix))]
fn read_token(_: &Path) -> io::Result<Vec<u8>> {
    Err(io::Error::other(
        "private file checks require Linux or macOS",
    ))
}
fn run() -> io::Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() == 1 && args[0] == "--help" {
        println!("Usage: lts-control-client TOKEN_PATH status|start|restart|stop [PORT]\nUses an existing TCP loopback Iroh tunnel; default port 7462.");
        return Ok(());
    }
    if !(2..=3).contains(&args.len()) {
        return Err(io::Error::other(
            "Usage: lts-control-client TOKEN_PATH status|start|restart|stop [PORT]",
        ));
    }
    let operation = args[1]
        .to_str()
        .filter(|s| matches!(*s, "status" | "start" | "restart" | "stop"))
        .ok_or_else(|| io::Error::other("invalid operation"))?;
    let port = if let Some(port) = args.get(2) {
        port.to_str()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&p| p != 0)
            .ok_or_else(|| io::Error::other("invalid port"))?
    } else {
        7462
    };
    let mut token = read_token(Path::new(&args[0]))?;
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let deadline = Instant::now() + TIMEOUT;
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    stream.set_write_timeout(Some(
        deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "request deadline exceeded"))?,
    ))?;
    let mut request = Vec::with_capacity(80);
    request.extend_from_slice(&token);
    request.push(b' ');
    request.extend_from_slice(operation.as_bytes());
    request.push(b'\n');
    stream.write_all(&request)?;
    request.fill(0);
    let mut response = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "response deadline exceeded"))?;
        stream.set_read_timeout(Some(remaining))?;
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        if response.len() + count > LIMIT {
            return Err(io::Error::other("response exceeds 1 MiB limit"));
        }
        response.extend_from_slice(&chunk[..count]);
        if response.contains(&b'\n') {
            break;
        }
    }
    // Never relay a server response that echoes this credential, including
    // different hexadecimal letter casing. Emit nothing on invalid UTF-8.
    if response
        .windows(token.len())
        .any(|w| w.eq_ignore_ascii_case(&token))
    {
        token.fill(0);
        return Err(io::Error::other(
            "response suppressed because it contains the authentication token",
        ));
    }
    token.fill(0);
    let response =
        std::str::from_utf8(&response).map_err(|_| io::Error::other("response is not UTF-8"))?;
    // Avoid terminal control sequences in an untrusted control response.
    let safe: String = response
        .chars()
        .flat_map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\r' | '\t') {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect();
    if !safe.ends_with('\n') || safe.lines().count() != 1 || !safe.starts_with("OK ") {
        return Err(io::Error::other("missing or unsuccessful worker acknowledgement"));
    }
    io::stdout().write_all(safe.as_bytes())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("control request failed: {error}");
        std::process::exit(1)
    }
}
