//! Local configuration and security diagnostics (`public-iroh doctor`).
//!
//! Never reads, logs, or prints secret key contents or raw endpoint tickets.

use crate::manifest::sha256_hex;
use crate::IpNetwork;
use iroh::TransportAddr;
use iroh_tickets::endpoint::EndpointTicket;
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
};

/// Default loopback hub port checked by `doctor`.
pub const DEFAULT_HUB_PORT: u16 = 7420;

/// Options controlling [`run_doctor`].
#[derive(Clone, Debug)]
pub struct DoctorOptions {
    pub ticket_or_state_path: Option<PathBuf>,
    pub key_path: Option<PathBuf>,
    pub port: u16,
    pub network: IpNetwork,
    pub lan_only_env: bool,
    pub mdns_env: bool,
}

impl Default for DoctorOptions {
    fn default() -> Self {
        let lan_only_env = std::env::var("LAFTO_LAN_ONLY").as_deref() == Ok("1");
        let mdns_env = std::env::var("LAFTO_MDNS").as_deref() == Ok("1");
        let network = if lan_only_env {
            IpNetwork::LocalDiscovery
        } else if mdns_env {
            IpNetwork::InternetAndLan
        } else {
            IpNetwork::Internet
        };
        let port = std::env::var("LAFTO_HUB_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(DEFAULT_HUB_PORT);
        Self {
            ticket_or_state_path: None,
            key_path: None,
            port,
            network,
            lan_only_env,
            mdns_env,
        }
    }
}

/// Severity status of an individual doctor check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
    Skip,
}

impl CheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }
}

/// Result of a single diagnostic check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    pub metadata: serde_json::Value,
}

impl DoctorCheck {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "status": self.status.as_str(),
            "detail": self.detail,
            "metadata": self.metadata,
        })
    }
}

/// Aggregated report returned by [`run_doctor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": self.ok,
            "checks": self.checks.iter().map(DoctorCheck::to_json).collect::<Vec<_>>(),
        })
    }
}

/// Run local gateway/client health and hygiene checks without leaking secrets or tickets.
pub fn run_doctor(options: &DoctorOptions) -> DoctorReport {
    let mut checks = Vec::new();

    let (resolved_ticket, resolved_key, resolved_dir) = resolve_paths(options);

    if let Some(dir) = &resolved_dir {
        checks.push(check_state_dir_permissions(dir));
    }
    checks.push(check_key_permissions(resolved_key.as_deref()));
    checks.push(check_local_port(options.port));
    checks.push(check_mdns_config(options));
    checks.push(check_ticket_syntax(resolved_ticket.as_deref()));

    let ok = checks.iter().all(|c| c.status != CheckStatus::Fail);
    DoctorReport { ok, checks }
}

fn resolve_paths(options: &DoctorOptions) -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    let mut ticket_path = None;
    let mut key_path = options.key_path.clone();
    let mut state_dir = None;

    if let Some(path) = &options.ticket_or_state_path {
        if path.is_dir() {
            state_dir = Some(path.clone());
            let candidate_ticket = path.join("public.ticket");
            if candidate_ticket.exists() {
                ticket_path = Some(candidate_ticket);
            }
            if key_path.is_none() {
                let candidate_key = path.join("public-gateway.key");
                if candidate_key.exists() {
                    key_path = Some(candidate_key);
                }
            }
        } else {
            ticket_path = Some(path.clone());
            if key_path.is_none() {
                if let Some(parent) = path.parent() {
                    let sibling_key = parent.join("public-gateway.key");
                    if sibling_key.exists() {
                        key_path = Some(sibling_key);
                    }
                }
            }
        }
    }

    (ticket_path, key_path, state_dir)
}

fn check_state_dir_permissions(dir: &Path) -> DoctorCheck {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match fs::metadata(dir) {
            Ok(meta) => {
                let mode = meta.mode() & 0o777;
                if mode & 0o077 == 0 {
                    DoctorCheck {
                        name: "state_dir_permissions".into(),
                        status: CheckStatus::Ok,
                        detail: format!("state directory mode {mode:04o} restricts group/other"),
                        metadata: serde_json::json!({
                            "path": dir.display().to_string(),
                            "mode": format!("{mode:04o}"),
                            "expected_max_mode": "0700",
                        }),
                    }
                } else {
                    DoctorCheck {
                        name: "state_dir_permissions".into(),
                        status: CheckStatus::Fail,
                        detail: format!(
                            "state directory mode {mode:04o} is too permissive; expected 0700"
                        ),
                        metadata: serde_json::json!({
                            "path": dir.display().to_string(),
                            "mode": format!("{mode:04o}"),
                            "expected_max_mode": "0700",
                        }),
                    }
                }
            }
            Err(err) => DoctorCheck {
                name: "state_dir_permissions".into(),
                status: CheckStatus::Fail,
                detail: format!("failed to stat state directory: {err}"),
                metadata: serde_json::json!({
                    "path": dir.display().to_string(),
                }),
            },
        }
    }
    #[cfg(not(unix))]
    {
        DoctorCheck {
            name: "state_dir_permissions".into(),
            status: CheckStatus::Ok,
            detail: "POSIX directory mode check not applicable on this platform".into(),
            metadata: serde_json::json!({
                "path": dir.display().to_string(),
            }),
        }
    }
}

/// Check that the gateway key file exists with strict `0600` permissions on Unix.
/// Never opens or reads the key file contents.
pub fn check_key_permissions(key_path: Option<&Path>) -> DoctorCheck {
    let Some(path) = key_path else {
        return DoctorCheck {
            name: "key_permissions".into(),
            status: CheckStatus::Skip,
            detail: "no key file specified or found alongside ticket".into(),
            metadata: serde_json::json!({ "expected_mode": "0600" }),
        };
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match fs::metadata(path) {
            Ok(meta) => {
                if !meta.is_file() {
                    return DoctorCheck {
                        name: "key_permissions".into(),
                        status: CheckStatus::Fail,
                        detail: "key path is not a regular file".into(),
                        metadata: serde_json::json!({
                            "path": path.display().to_string(),
                        }),
                    };
                }
                let mode = meta.mode() & 0o777;
                if mode == 0o600 {
                    DoctorCheck {
                        name: "key_permissions".into(),
                        status: CheckStatus::Ok,
                        detail: "key file permissions are 0600".into(),
                        metadata: serde_json::json!({
                            "path": path.display().to_string(),
                            "mode": format!("{mode:04o}"),
                            "expected_mode": "0600",
                        }),
                    }
                } else {
                    DoctorCheck {
                        name: "key_permissions".into(),
                        status: CheckStatus::Fail,
                        detail: format!(
                            "key file permissions are {mode:04o}; expected 0600 (run chmod 600)"
                        ),
                        metadata: serde_json::json!({
                            "path": path.display().to_string(),
                            "mode": format!("{mode:04o}"),
                            "expected_mode": "0600",
                        }),
                    }
                }
            }
            Err(err) => DoctorCheck {
                name: "key_permissions".into(),
                status: CheckStatus::Fail,
                detail: format!("unable to inspect key file metadata: {err}"),
                metadata: serde_json::json!({
                    "path": path.display().to_string(),
                }),
            },
        }
    }

    #[cfg(not(unix))]
    {
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() => DoctorCheck {
                name: "key_permissions".into(),
                status: CheckStatus::Ok,
                detail: "key file present (POSIX 0600 check not applicable on this platform)".into(),
                metadata: serde_json::json!({
                    "path": path.display().to_string(),
                }),
            },
            Ok(_) => DoctorCheck {
                name: "key_permissions".into(),
                status: CheckStatus::Fail,
                detail: "key path is not a regular file".into(),
                metadata: serde_json::json!({
                    "path": path.display().to_string(),
                }),
            },
            Err(err) => DoctorCheck {
                name: "key_permissions".into(),
                status: CheckStatus::Fail,
                detail: format!("unable to inspect key file metadata: {err}"),
                metadata: serde_json::json!({
                    "path": path.display().to_string(),
                }),
            },
        }
    }
}

/// Check whether `127.0.0.1:<port>` is currently bindable or already in use.
pub fn check_local_port(port: u16) -> DoctorCheck {
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => {
            let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
            drop(listener);
            DoctorCheck {
                name: "local_port".into(),
                status: CheckStatus::Ok,
                detail: format!("127.0.0.1:{bound_port} is available"),
                metadata: serde_json::json!({
                    "port": bound_port,
                    "available": true,
                }),
            }
        }
        Err(err) => DoctorCheck {
            name: "local_port".into(),
            status: CheckStatus::Warn,
            detail: format!("127.0.0.1:{port} is already in use or unbindable ({err})"),
            metadata: serde_json::json!({
                "port": port,
                "available": false,
            }),
        },
    }
}

/// Report mDNS and local-discovery configuration.
pub fn check_mdns_config(options: &DoctorOptions) -> DoctorCheck {
    let mdns_enabled = options.network != IpNetwork::Internet;
    let network_mode = match options.network {
        IpNetwork::Internet => "internet",
        IpNetwork::InternetAndLan => "internet_and_lan",
        IpNetwork::LocalDiscovery => "local_discovery",
    };

    let (status, detail) = if options.lan_only_env && options.mdns_env {
        (
            CheckStatus::Warn,
            "both LAFTO_LAN_ONLY=1 and LAFTO_MDNS=1 are set; LAFTO_LAN_ONLY takes precedence"
                .to_owned(),
        )
    } else if mdns_enabled {
        (
            CheckStatus::Ok,
            format!("mDNS local discovery enabled ({network_mode})"),
        )
    } else {
        (
            CheckStatus::Ok,
            "mDNS local discovery disabled (internet mode)".to_owned(),
        )
    };

    DoctorCheck {
        name: "mdns_config".into(),
        status,
        detail,
        metadata: serde_json::json!({
            "network_mode": network_mode,
            "mdns_enabled": mdns_enabled,
            "lan_only": options.network == IpNetwork::LocalDiscovery,
        }),
    }
}

/// Validate ticket file syntax and check for accidental LAN address publication.
/// Emits only the SHA-256 hash and transport counts — never the raw ticket text.
pub fn check_ticket_syntax(ticket_path: Option<&Path>) -> DoctorCheck {
    let Some(path) = ticket_path else {
        return DoctorCheck {
            name: "ticket_syntax".into(),
            status: CheckStatus::Skip,
            detail: "no ticket file path provided".into(),
            metadata: serde_json::json!({}),
        };
    };

    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            return DoctorCheck {
                name: "ticket_syntax".into(),
                status: CheckStatus::Fail,
                detail: format!("failed to read ticket file: {err}"),
                metadata: serde_json::json!({
                    "path": path.display().to_string(),
                }),
            };
        }
    };

    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16384 {
        return DoctorCheck {
            name: "ticket_syntax".into(),
            status: CheckStatus::Fail,
            detail: "ticket file is empty or exceeds 16384-byte limit".into(),
            metadata: serde_json::json!({
                "path": path.display().to_string(),
                "bytes": trimmed.len(),
            }),
        };
    }

    let ticket: EndpointTicket = match trimmed.parse() {
        Ok(t) => t,
        Err(_) => {
            return DoctorCheck {
                name: "ticket_syntax".into(),
                status: CheckStatus::Fail,
                detail: "ticket syntax is invalid (failed EndpointTicket parse)".into(),
                metadata: serde_json::json!({
                    "path": path.display().to_string(),
                }),
            };
        }
    };

    let addr = ticket.endpoint_addr();
    let mut relay_count = 0usize;
    let mut ip_addr_count = 0usize;
    let mut custom_addr_count = 0usize;
    for transport in &addr.addrs {
        match transport {
            TransportAddr::Relay(_) => relay_count += 1,
            TransportAddr::Ip(_) => ip_addr_count += 1,
            TransportAddr::Custom(_) => custom_addr_count += 1,
            _ => {}
        }
    }

    let ticket_sha256 = sha256_hex(trimmed.as_bytes());
    let (status, detail) = if ip_addr_count > 0 {
        (
            CheckStatus::Warn,
            format!(
                "ticket syntax valid, but embeds {ip_addr_count} direct IP address(es); public invites should advertise relays only"
            ),
        )
    } else {
        (
            CheckStatus::Ok,
            format!("ticket syntax valid ({relay_count} relay, {custom_addr_count} custom addr)"),
        )
    };

    DoctorCheck {
        name: "ticket_syntax".into(),
        status,
        detail,
        metadata: serde_json::json!({
            "path": path.display().to_string(),
            "ticket_sha256": ticket_sha256,
            "relay_count": relay_count,
            "ip_addr_count": ip_addr_count,
            "custom_addr_count": custom_addr_count,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "public-iroh-doctor-{prefix}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn doctor_validates_ticket_without_leaking_ticket_or_key() {
        let dir = unique_temp_dir("valid");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod dir");
        }

        let key = SecretKey::generate();
        let secret_hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
        let key_path = dir.join("public-gateway.key");
        fs::write(&key_path, format!("{secret_hex}\n")).expect("write key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("chmod key");
        }

        let addr = iroh::EndpointAddr::new(key.public())
            .with_relay_url("https://relay.example.org".parse().expect("valid url"));
        let ticket_str = EndpointTicket::new(addr).to_string();
        let ticket_path = dir.join("public.ticket");
        fs::write(&ticket_path, format!("{ticket_str}\n")).expect("write ticket");

        let report = run_doctor(&DoctorOptions {
            ticket_or_state_path: Some(dir.clone()),
            key_path: None,
            port: 0,
            network: IpNetwork::Internet,
            lan_only_env: false,
            mdns_env: false,
        });
        assert!(report.ok, "expected doctor ok: {:?}", report.checks);

        let rendered = report.to_json().to_string();
        assert!(
            !rendered.contains(&secret_hex),
            "doctor report must never leak secret key"
        );
        assert!(
            !rendered.contains(&ticket_str),
            "doctor report must never leak raw ticket"
        );
        assert!(rendered.contains(&sha256_hex(ticket_str.as_bytes())));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn doctor_flags_permissive_key_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = unique_temp_dir("badmode");
        let key_path = dir.join("public-gateway.key");
        fs::write(&key_path, "dummy-not-read\n").expect("write dummy key");
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("chmod 644");

        let check = check_key_permissions(Some(&key_path));
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.detail.contains("0644"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_rejects_corrupted_ticket_and_warns_on_lan_ip() {
        let dir = unique_temp_dir("ticket-cases");
        let bad_ticket = dir.join("bad.ticket");
        fs::write(&bad_ticket, "not-a-valid-iroh-ticket\n").expect("write bad ticket");
        let check = check_ticket_syntax(Some(&bad_ticket));
        assert_eq!(check.status, CheckStatus::Fail);

        let key = SecretKey::generate();
        let addr_with_ip = iroh::EndpointAddr::new(key.public())
            .with_ip_addr("192.168.1.50:4444".parse().expect("valid ip"))
            .with_relay_url("https://relay.example.org".parse().expect("valid url"));
        let ip_ticket = dir.join("ip.ticket");
        fs::write(&ip_ticket, format!("{}\n", EndpointTicket::new(addr_with_ip)))
            .expect("write ip ticket");
        let ip_check = check_ticket_syntax(Some(&ip_ticket));
        assert_eq!(ip_check.status, CheckStatus::Warn);

        let _ = fs::remove_dir_all(&dir);
    }
}
