//! Loopback-only Iroh transport launcher and fleet status CLI. SSH continues to authenticate both endpoints.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
mod status;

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
#[cfg(unix)]
fn secure_random_hex() -> Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
#[cfg(unix)]
fn atomic_private(path: &Path, value: &str) -> Result<()> {
    let parent = path.parent().ok_or("missing output directory")?;
    let tmp = parent.join(format!(".pending-{}", secure_random_hex()?));
    let result = (|| -> Result<()> {
        save(&tmp, value)?;
        fs::rename(&tmp, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
#[cfg(unix)]
fn prepare_service(dir: &Path) -> Result<(String, fs::File)> {
    use std::os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    };
    unsafe extern "C" {
        fn geteuid() -> u32;
        fn flock(fd: i32, operation: i32) -> i32;
    }
    if !dir.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let meta = fs::symlink_metadata(dir)?;
    let uid = unsafe { geteuid() };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(
            "service directory must be owned by this user, not a symlink, and private (0700)"
                .into(),
        );
    }
    let lock_path = dir.join("service.lock");
    if let Ok(meta) = fs::symlink_metadata(&lock_path) {
        if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err("unsafe service lock file".into());
        }
    }
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path)?;
    if unsafe { flock(lock.as_raw_fd(), 2 | 4) } != 0 {
        return Err("another service instance already owns this directory".into());
    }
    let path = dir.join("iroh_secret.key");
    let secret = match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if !meta.is_file()
                || meta.uid() != uid
                || meta.mode() & 0o777 != 0o600
                || meta.len() > 128
            {
                return Err("identity must be a regular, user-owned 0600 file".into());
            }
            let mut raw = String::new();
            fs::File::open(&path)?.take(130).read_to_string(&mut raw)?;
            let value = raw.trim();
            if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid persisted Iroh identity; refusing to replace it".into());
            }
            value.to_owned()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let value = secure_random_hex()?;
            atomic_private(&path, &value)?;
            value
        }
        Err(e) => return Err(e.into()),
    };
    Ok((secret, lock))
}
const USAGE: &str = "\
lts-fleet status [--hub http://127.0.0.1:7420] [--json]
lts-fleet hub|ssh|control [ticket-file] [local-port]
lts-fleet offer-ssh NEW-ticket-file
lts-fleet serve-ssh|serve-control PRIVATE-DIRECTORY";

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliCommand {
    Help,
    Status(status::StatusArgs),
    Transport {
        mode: String,
        default_port: u16,
        args: Vec<String>,
    },
}

fn parse_cli(args: &[String]) -> std::result::Result<CliCommand, String> {
    let Some(mode) = args.first() else {
        return Ok(CliCommand::Help);
    };
    if mode == "--help" || mode == "-h" {
        return Ok(CliCommand::Help);
    }
    if mode == "status" {
        return Ok(CliCommand::Status(status::parse_status_args(&args[1..])?));
    }
    if args.len() > 3 {
        return Err("too many arguments; use --help".into());
    }
    let default_port = match mode.as_str() {
        "hub" => 7420,
        "control" | "serve-control" => 7462,
        "ssh" | "offer-ssh" | "serve-ssh" => 7422,
        _ => return Err("unknown transport".into()),
    };
    let persistent = mode == "serve-ssh" || mode == "serve-control";
    if persistent && args.len() != 2 {
        return Err("persistent listener requires a private directory".into());
    }
    if mode == "control" && args.len() < 2 {
        return Err("control requires a private ticket file".into());
    }
    Ok(CliCommand::Transport {
        mode: mode.clone(),
        default_port,
        args: args.to_vec(),
    })
}

fn main() -> Result<()> {
    let raw_args: Vec<_> = env::args().skip(1).collect();
    let (mode, default, args) = match parse_cli(&raw_args)? {
        CliCommand::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        CliCommand::Status(status_args) => {
            return status::run_status(&status_args);
        }
        CliCommand::Transport {
            mode,
            default_port,
            args,
        } => (mode, default_port, args),
    };
    let persistent = mode == "serve-ssh" || mode == "serve-control";
    let mut path = if let Some(path) = args.get(1) {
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
    #[cfg(unix)]
    let _service_lock = if persistent {
        let (secret, lock) = prepare_service(&path)?;
        pipe.env("IROH_SECRET", secret);
        path = path.join(if mode == "serve-control" {
            "control_ticket.txt"
        } else {
            "ssh_ticket.txt"
        });
        Some(lock)
    } else {
        None
    };
    #[cfg(not(unix))]
    if persistent {
        return Err(
            "persistent listeners currently require Linux or macOS for private identity storage"
                .into(),
        );
    }
    if mode == "offer-ssh" || persistent {
        if mode == "offer-ssh" && (args.len() != 2 || path.exists()) {
            return Err("provide a new private ticket path".into());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return Err("ticket parent directory must already exist".into());
        }
        let target = addr(if mode == "serve-control" { 7461 } else { 22 });
        std::net::TcpStream::connect_timeout(&target.into(), Duration::from_secs(2))?;
        pipe.args(["listen-tcp", "--host", &target.to_string()]);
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
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("dumbpipe stderr pipe was not captured".into());
    };
    let reader = io::BufReader::new(stderr);
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("could not read dumbpipe status output".into());
            }
        };
        if (mode == "offer-ssh" && !saved) || persistent {
            if let Some(t) = line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .find(|s| valid_ticket(s))
            {
                #[cfg(unix)]
                let result = if persistent {
                    atomic_private(&path, t)
                } else {
                    save(&path, t)
                };
                #[cfg(not(unix))]
                let result = save(&path, t);
                if let Err(e) = result {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
                saved = true;
                eprintln!(
                    "{mode} ticket saved to {}. Keep this process running.",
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
    if (mode == "offer-ssh" || persistent) && !saved {
        return Err(
            "dumbpipe exited without emitting a valid endpoint ticket; no ticket was saved".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn cli_parses_help_and_status_modes() {
        assert_eq!(parse_cli(&vec_args(&[])), Ok(CliCommand::Help));
        assert_eq!(parse_cli(&vec_args(&["--help"])), Ok(CliCommand::Help));
        assert_eq!(parse_cli(&vec_args(&["-h"])), Ok(CliCommand::Help));

        assert_eq!(
            parse_cli(&vec_args(&["status"])),
            Ok(CliCommand::Status(status::StatusArgs {
                hub_url: None,
                json: false,
                help: false,
            }))
        );
        assert_eq!(
            parse_cli(&vec_args(&[
                "status",
                "--hub",
                "http://127.0.0.1:7420",
                "--json"
            ])),
            Ok(CliCommand::Status(status::StatusArgs {
                hub_url: Some("http://127.0.0.1:7420".into()),
                json: true,
                help: false,
            }))
        );
    }

    #[test]
    fn cli_preserves_all_existing_transport_subcommands() {
        for (args, expected_mode, expected_port) in [
            (vec_args(&["hub"]), "hub", 7420),
            (vec_args(&["hub", "/tmp/hub_ticket.txt", "7420"]), "hub", 7420),
            (vec_args(&["ssh"]), "ssh", 7422),
            (vec_args(&["offer-ssh", "/tmp/new_ticket.txt"]), "offer-ssh", 7422),
            (vec_args(&["control", "/tmp/control_ticket.txt"]), "control", 7462),
            (vec_args(&["serve-ssh", "/tmp/private-dir"]), "serve-ssh", 7422),
            (
                vec_args(&["serve-control", "/tmp/private-dir"]),
                "serve-control",
                7462,
            ),
        ] {
            let cmd = parse_cli(&args).expect("expected valid transport command");
            assert_eq!(
                cmd,
                CliCommand::Transport {
                    mode: expected_mode.to_owned(),
                    default_port: expected_port,
                    args,
                }
            );
        }

        // Preserve existing error validation
        assert_eq!(
            parse_cli(&vec_args(&["control"])),
            Err("control requires a private ticket file".into())
        );
        assert_eq!(
            parse_cli(&vec_args(&["serve-ssh"])),
            Err("persistent listener requires a private directory".into())
        );
        assert_eq!(
            parse_cli(&vec_args(&["serve-control", "/a", "/b"])),
            Err("persistent listener requires a private directory".into())
        );
        assert_eq!(
            parse_cli(&vec_args(&["unknown"])),
            Err("unknown transport".into())
        );
        assert_eq!(
            parse_cli(&vec_args(&["hub", "a", "b", "c"])),
            Err("too many arguments; use --help".into())
        );
    }

    #[test]
    fn valid_ticket_checks_prefix_length_and_charset() {
        let good = format!("endpoint{}", "a1b2c3d4e5".repeat(6));
        assert!(valid_ticket(&good));
        assert!(!valid_ticket("endpointshort"));
        assert!(!valid_ticket(&format!("other{}", "a1b2c3d4e5".repeat(6))));
        assert!(!valid_ticket(&format!("endpoint{}!", "a1b2c3d4e5".repeat(6))));
    }
}
