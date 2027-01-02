//! Sends a single authorized operation through an existing loopback Iroh tunnel.
#![deny(clippy::unwrap_used, clippy::expect_used)]

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

struct ZeroizingBytes(Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

fn validate_token_bytes(raw: &[u8]) -> io::Result<Vec<u8>> {
    let trimmed = if raw.len() == 65 && raw.last() == Some(&b'\n') {
        &raw[..64]
    } else {
        raw
    };
    if trimmed.len() != 64 || !trimmed.iter().all(u8::is_ascii_hexdigit) {
        return Err(io::Error::other(
            "token must contain exactly 64 hexadecimal characters, optionally followed by LF",
        ));
    }
    Ok(trimmed.to_vec())
}

#[cfg(unix)]
fn read_token(path: &Path) -> io::Result<ZeroizingBytes> {
    // Linux O_NOFOLLOW and Darwin O_NOFOLLOW; unsupported Unix targets fail below.
    #[cfg(target_os = "linux")]
    const NOFOLLOW: i32 = 0x20000;
    #[cfg(target_os = "macos")]
    const NOFOLLOW: i32 = 0x100;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    compile_error!("control client supports Linux and macOS only");

    // SAFETY: Standard POSIX libc function `geteuid` with exact C ABI signature.
    unsafe extern "C" {
        fn geteuid() -> u32;
    }

    // SAFETY: `geteuid()` is a thread-safe POSIX syscall with no preconditions and always succeeds.
    let euid = unsafe { geteuid() };
    let before = fs::symlink_metadata(path)?;
    let valid = |m: &fs::Metadata| {
        m.file_type().is_file() && m.mode() & 0o7777 == 0o600 && m.uid() == euid && m.nlink() == 1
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
    let mut raw = ZeroizingBytes(Vec::with_capacity(66));
    Read::by_ref(&mut file).take(66).read_to_end(&mut raw.0)?;
    Ok(ZeroizingBytes(validate_token_bytes(&raw.0)?))
}

#[cfg(not(unix))]
fn read_token(_: &Path) -> io::Result<ZeroizingBytes> {
    Err(io::Error::other(
        "private file checks require Linux or macOS",
    ))
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(unix)]
fn generate_nonce_hex() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    let mut urandom = File::open("/dev/urandom")?;
    urandom.read_exact(&mut bytes)?;
    Ok(encode_hex_lower(&bytes))
}

#[cfg(not(unix))]
fn generate_nonce_hex() -> io::Result<String> {
    Err(io::Error::other(
        "cryptographic nonce generation requires Linux or macOS",
    ))
}

fn current_unix_secs() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| io::Error::other("system clock is before UNIX epoch"))
}

fn build_request(token: &[u8], operation: &str, ts: u64, nonce_hex: &str) -> ZeroizingBytes {
    let suffix = format!(" {operation} ts={ts} nonce={nonce_hex}\n");
    let mut request = Vec::with_capacity(token.len() + suffix.len());
    request.extend_from_slice(token);
    request.extend_from_slice(suffix.as_bytes());
    ZeroizingBytes(request)
}

fn contains_token_echo(response: &[u8], token: &[u8]) -> bool {
    if token.is_empty() || response.len() < token.len() {
        return false;
    }
    response
        .windows(token.len())
        .any(|w| w.eq_ignore_ascii_case(token))
}

fn escape_control_chars(input: &str) -> String {
    // Avoid terminal control sequences in an untrusted control response.
    input
        .chars()
        .flat_map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\r' | '\t') {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

fn sanitize_and_validate_response(response: &[u8], token: &[u8]) -> io::Result<String> {
    // Never relay a server response that echoes this credential, including
    // different hexadecimal letter casing. Emit nothing on invalid UTF-8.
    if contains_token_echo(response, token) {
        return Err(io::Error::other(
            "response suppressed because it contains the authentication token",
        ));
    }
    let text =
        std::str::from_utf8(response).map_err(|_| io::Error::other("response is not UTF-8"))?;
    let safe = escape_control_chars(text);
    if !safe.ends_with('\n') || safe.lines().count() != 1 || !safe.starts_with("OK ") {
        return Err(io::Error::other(
            "missing or unsuccessful worker acknowledgement",
        ));
    }
    Ok(safe)
}

fn read_response_line<R: Read>(
    reader: &mut R,
    mut on_before_read: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let mut response = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        on_before_read()?;
        let count = reader.read(&mut chunk)?;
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
    Ok(response)
}

fn exchange_request<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    token: &[u8],
    operation: &str,
    on_before_read: impl FnMut() -> io::Result<()>,
) -> io::Result<String> {
    let ts = current_unix_secs()?;
    let nonce = generate_nonce_hex()?;
    let request = build_request(token, operation, ts, &nonce);
    writer.write_all(&request.0)?;
    drop(request);
    let response = read_response_line(reader, on_before_read)?;
    sanitize_and_validate_response(&response, token)
}

fn send_request(token: &[u8], operation: &str, port: u16) -> io::Result<String> {
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let deadline = Instant::now() + TIMEOUT;
    let stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    stream.set_write_timeout(Some(
        deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "request deadline exceeded"))?,
    ))?;
    let mut reader = &stream;
    let mut writer = &stream;
    exchange_request(&mut reader, &mut writer, token, operation, || {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "response deadline exceeded"))?;
        stream.set_read_timeout(Some(remaining))
    })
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
    let token = read_token(Path::new(&args[0]))?;
    let safe = send_request(&token.0, operation, port)?;
    drop(token);
    io::stdout().write_all(safe.as_bytes())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("control request failed: {error}");
        std::process::exit(1)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    const TOKEN_HEX: &[u8; 64] =
        b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let dir = env::temp_dir().join(format!(
                "lts-control-client-test-{label}-{}-{}",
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
    fn validate_token_bytes_checks_length_and_hex() {
        assert_eq!(validate_token_bytes(TOKEN_HEX).unwrap(), TOKEN_HEX);
        let mut with_lf = TOKEN_HEX.to_vec();
        with_lf.push(b'\n');
        assert_eq!(validate_token_bytes(&with_lf).unwrap(), TOKEN_HEX);

        assert!(validate_token_bytes(&TOKEN_HEX[..63]).is_err());
        let mut non_hex = *TOKEN_HEX;
        non_hex[0] = b'z';
        assert!(validate_token_bytes(&non_hex).is_err());
        let mut crlf = TOKEN_HEX.to_vec();
        crlf.extend_from_slice(b"\r\n");
        assert!(validate_token_bytes(&crlf).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn read_token_enforces_private_file_invariants() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("read-token");
        let good = tmp.path.join("good.token");
        let mut content = TOKEN_HEX.to_vec();
        content.push(b'\n');
        write_token_file(&good, &content, 0o600);
        assert_eq!(read_token(&good).unwrap().0, TOKEN_HEX);

        // Mode 0644 rejected
        let loose = tmp.path.join("loose.token");
        write_token_file(&loose, TOKEN_HEX, 0o644);
        assert!(read_token(&loose).is_err());

        // Symlink rejected
        let link = tmp.path.join("link.token");
        symlink(&good, &link).unwrap();
        assert!(read_token(&link).is_err());

        // Hardlink rejected
        let h1 = tmp.path.join("h1.token");
        let h2 = tmp.path.join("h2.token");
        write_token_file(&h1, TOKEN_HEX, 0o600);
        fs::hard_link(&h1, &h2).unwrap();
        assert!(read_token(&h1).is_err());
    }

    #[test]
    fn nonce_generation_and_request_building_produce_fresh_replay_fields() {
        let n1 = generate_nonce_hex().unwrap();
        let n2 = generate_nonce_hex().unwrap();
        assert_eq!(n1.len(), 32);
        assert_eq!(n2.len(), 32);
        assert!(n1.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(n1, n2);

        let req = build_request(TOKEN_HEX, "restart", 1_700_000_000, &n1);
        let expected = format!(
            "{} restart ts=1700000000 nonce={n1}\n",
            std::str::from_utf8(TOKEN_HEX).unwrap()
        );
        assert_eq!(req.0, expected.as_bytes());
    }

    #[test]
    fn escape_control_chars_neutralizes_terminal_escape_sequences() {
        let raw = "OK state=active\x1b[31m\x07\x00\x08\u{009b}2J\tcol\n";
        let escaped = escape_control_chars(raw);
        assert!(!escaped.contains('\x1b'));
        assert!(!escaped.contains('\x07'));
        assert!(!escaped.contains('\x00'));
        assert!(!escaped.contains('\x08'));
        assert!(!escaped.contains('\u{009b}'));
        assert!(escaped.contains("\\u{1b}[31m"));
        assert!(escaped.contains("\\u{7}"));
        assert!(escaped.contains("\\u{0}"));
        assert!(escaped.contains("\\u{8}"));
        assert!(escaped.contains("\\u{9b}2J"));
        assert!(escaped.contains('\t'));
        assert!(escaped.ends_with('\n'));
    }

    #[test]
    fn token_echo_suppression_blocks_exact_and_case_variant_leaks() {
        let tok_lower = std::str::from_utf8(TOKEN_HEX).unwrap();
        let tok_upper = tok_lower.to_ascii_uppercase();

        let exact_echo = format!("OK leaked={tok_lower}\n");
        assert!(contains_token_echo(exact_echo.as_bytes(), TOKEN_HEX));
        assert!(sanitize_and_validate_response(exact_echo.as_bytes(), TOKEN_HEX).is_err());

        let upper_echo = format!("OK leaked={tok_upper}\n");
        assert!(contains_token_echo(upper_echo.as_bytes(), TOKEN_HEX));
        assert!(sanitize_and_validate_response(upper_echo.as_bytes(), TOKEN_HEX).is_err());

        // Safe OK response succeeds
        let ok = b"OK state=active progress=start=1,end=10\n";
        assert!(!contains_token_echo(ok, TOKEN_HEX));
        assert_eq!(
            sanitize_and_validate_response(ok, TOKEN_HEX).unwrap(),
            "OK state=active progress=start=1,end=10\n"
        );

        // Non-OK, multiline, missing trailing newline, and non-UTF8 rejected
        assert!(sanitize_and_validate_response(b"ERR unauthorized\n", TOKEN_HEX).is_err());
        assert!(sanitize_and_validate_response(b"OK one\nOK two\n", TOKEN_HEX).is_err());
        assert!(sanitize_and_validate_response(b"OK missing-lf", TOKEN_HEX).is_err());
        assert!(sanitize_and_validate_response(b"OK \xff\xfe\n", TOKEN_HEX).is_err());
    }

    #[test]
    fn exchange_request_transmits_fresh_ts_and_nonce_and_sanitizes_reply() {
        let mut wire1 = Vec::new();
        let mut reply1 = io::Cursor::new(b"OK state=active\x1b[31m\n".as_slice());
        let out1 = exchange_request(&mut reply1, &mut wire1, TOKEN_HEX, "status", || Ok(()))
            .unwrap();
        assert_eq!(out1, "OK state=active\\u{1b}[31m\n");

        let mut wire2 = Vec::new();
        let mut reply2 = io::Cursor::new(b"OK state=active\n".as_slice());
        let out2 = exchange_request(&mut reply2, &mut wire2, TOKEN_HEX, "status", || Ok(()))
            .unwrap();
        assert_eq!(out2, "OK state=active\n");

        let parse_req = |raw: &[u8]| -> (u64, String) {
            let line = std::str::from_utf8(raw).unwrap();
            let trimmed = line.strip_suffix('\n').unwrap();
            let parts: Vec<&str> = trimmed.split(' ').collect();
            assert_eq!(parts.len(), 4);
            assert_eq!(parts[0].as_bytes(), TOKEN_HEX);
            assert_eq!(parts[1], "status");
            let ts: u64 = parts[2].strip_prefix("ts=").unwrap().parse().unwrap();
            let nonce = parts[3].strip_prefix("nonce=").unwrap().to_string();
            assert_eq!(nonce.len(), 32);
            assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
            (ts, nonce)
        };

        let (ts1, nonce1) = parse_req(&wire1);
        let (ts2, nonce2) = parse_req(&wire2);
        let now = current_unix_secs().unwrap();
        assert!(now.abs_diff(ts1) <= 5);
        assert!(now.abs_diff(ts2) <= 5);
        assert_ne!(nonce1, nonce2);

        // Echoed token (uppercase variant) is suppressed during exchange
        let echoed = format!(
            "OK {}\n",
            std::str::from_utf8(TOKEN_HEX).unwrap().to_ascii_uppercase()
        );
        let mut wire3 = Vec::new();
        let mut reply3 = io::Cursor::new(echoed.as_bytes());
        assert!(exchange_request(&mut reply3, &mut wire3, TOKEN_HEX, "status", || Ok(())).is_err());

        // Response exceeding 1 MiB limit is rejected
        let oversized = vec![b'a'; LIMIT + 1];
        let mut wire4 = Vec::new();
        let mut reply4 = io::Cursor::new(oversized.as_slice());
        assert!(exchange_request(&mut reply4, &mut wire4, TOKEN_HEX, "status", || Ok(())).is_err());
    }
}
