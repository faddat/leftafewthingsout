//! Loopback-only Iroh transport launcher. SSH continues to authenticate both endpoints.
use std::{
    env, fs,
    io::{self, BufRead, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn addr(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
}

fn ticket(path: &Path) -> Result<String> {
    let raw = fs::read_to_string(path)?;
    let t = raw.trim();
    if !t.starts_with("endpoint")
        || t.len() < 50
        || t.len() > 4096
        || !t.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err("invalid Iroh endpoint ticket".into());
    }
    Ok(t.to_owned())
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
    let default = match mode.as_str() {
        "hub" => 7420,
        "ssh" | "offer-ssh" => 7422,
        _ => return Err("unknown transport".into()),
    };
    let path = args.get(1).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env::var_os("HOME").unwrap_or_default())
            .join(".config/leftafewthingsout")
            .join(format!("{mode}_ticket.txt"))
    });
    let mut pipe = Command::new("dumbpipe");
    pipe.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if mode == "offer-ssh" {
        if args.len() != 2 || path.exists() {
            return Err("provide a new private ticket path".into());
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
    for line in reader.lines().map_while(std::result::Result::ok) {
        if mode == "offer-ssh" && !saved {
            if let Some(t) = line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .find(|s| s.starts_with("endpoint") && s.len() >= 50)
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
        return Err("dumbpipe exited unsuccessfully".into());
    }
    Ok(())
}
