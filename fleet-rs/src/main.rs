//! Loopback-only Iroh transport launcher. SSH continues to authenticate both endpoints.
use std::{
    env, fs,
    io::{self, BufRead, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn addr(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
}

fn valid_ticket(t: &str) -> bool {
    t.starts_with("endpoint")
        && (50..=4096).contains(&t.len())
        && t.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn ticket(path: &Path) -> Result<String> {
    let file = fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err("ticket must be a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(
                "ticket file is accessible to other users; set its permissions to 0600".into(),
            );
        }
    }
    let mut raw = String::new();
    file.take(8193).read_to_string(&mut raw)?;
    if raw.len() > 8192 || !valid_ticket(raw.trim()) {
        return Err("invalid Iroh endpoint ticket".into());
    }
    Ok(raw.trim().to_owned())
}
fn save(path: &Path, t: &str) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    writeln!(f, "{t}")?;
    f.sync_all()?;
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let Some(mode) = args.first() else {
        println!(
            "lts-fleet hub|ssh [ticket-file] [local-port]\nlts-fleet offer-ssh NEW-ticket-file"
        );
        return Ok(());
    };
    if mode == "--help" || mode == "-h" {
        println!(
            "lts-fleet hub|ssh [ticket-file] [local-port]\nlts-fleet offer-ssh NEW-ticket-file"
        );
        return Ok(());
    }
    if args.len() > 3 {
        return Err("too many arguments; use --help".into());
    }
    let default = match mode.as_str() {
        "hub" => 7420,
        "ssh" | "offer-ssh" => 7422,
        _ => return Err("unknown transport".into()),
    };
    let path = if let Some(path) = args.get(1) {
        PathBuf::from(path)
    } else {
        PathBuf::from(env::var_os("HOME").ok_or("HOME is unset; provide an explicit ticket file")?)
            .join(".config/leftafewthingsout")
            .join(format!("{mode}_ticket.txt"))
    };
    let mut pipe = Command::new("dumbpipe");
    pipe.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if mode == "offer-ssh" {
        if args.len() != 2 || path.exists() {
            return Err("provide a new private ticket path".into());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return Err("ticket parent directory must already exist".into());
        }
        std::net::TcpStream::connect_timeout(&addr(22).into(), Duration::from_secs(2))?;
        pipe.args(["listen-tcp", "--host", "127.0.0.1:22"]);
    } else {
        let port = args
            .get(2)
            .map(|p| p.parse::<u16>())
            .transpose()?
            .unwrap_or(default);
        if port < 1024 {
            return Err("use a nonprivileged local port".into());
        }
        let local = addr(port);
        drop(TcpListener::bind(local)?);
        pipe.args(["connect-tcp", "--addr", &local.to_string(), &ticket(&path)?]);
        eprintln!("Opening {mode} tunnel at {local}");
    }
    let mut child = pipe.spawn()?;
    let mut saved = false;
    // dumbpipe may print its generated private key to stderr. Never relay its raw logs.
    let reader = io::BufReader::new(child.stderr.take().unwrap());
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("could not read dumbpipe status output".into());
            }
        };
        if mode == "offer-ssh" && !saved {
            if let Some(t) = line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .find(|s| valid_ticket(s))
            {
                if let Err(e) = save(&path, t) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
                saved = true;
                eprintln!(
                    "SSH ticket saved to {}. Keep this process running.",
                    path.display()
                );
            }
        }
        if line.contains("unable to bind endpoint") {
            eprintln!("Iroh endpoint bind failed")
        }
    }
    if !child.wait()?.success() {
        return Err("dumbpipe exited unsuccessfully; check the executable version, network availability, and local port".into());
    }
    if mode == "offer-ssh" && !saved {
        return Err(
            "dumbpipe exited without emitting a valid endpoint ticket; no ticket was saved".into(),
        );
    }
    Ok(())
}
