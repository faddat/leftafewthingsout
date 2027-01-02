//! Public contributor protocol only. Never forward unparsed HTTP or arbitrary TCP.
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
    Request, Response,
};
use hyper_util::rt::TokioIo;
use iroh::{endpoint::Connection, Endpoint, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use std::{
    convert::Infallible,
    fs,
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, time::timeout};

type Reply = Response<Full<Bytes>>;
const DUMB: &[u8] = b"DUMBPIPEV0";
const NATIVE: &[u8] = b"/lafto/hub/1";
const INFO: &str = "/public/info";
fn reply(code: u16, data: impl Into<Bytes>) -> Reply {
    Response::builder()
        .status(code)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(Full::new(data.into()))
        .unwrap()
}
fn error(code: u16) -> Reply {
    reply(code, format!(r#"{{"ok":false,"status":{code}}}"#))
}
fn allowed(method: &str, path: &str) -> bool {
    match (method, path) {
        ("GET", "/health" | INFO | "/public/leaderboard")
        | ("POST", "/public/register" | "/public/lease" | "/public/submit") => true,
        ("GET", p) => p
            .strip_prefix("/public/node/pub_")
            .is_some_and(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        _ => false,
    }
}
struct Gateway {
    client: reqwest::Client,
    port: u16,
    registrations: Mutex<(Instant, u32)>,
    requests: Semaphore,
}
impl Gateway {
    fn new(port: u16) -> Self {
        Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            port,
            registrations: Mutex::new((Instant::now(), 0)),
            requests: Semaphore::new(16),
        }
    }
    async fn handle(&self, req: Request<Incoming>) -> Reply {
        let uri = req.uri();
        let path = uri.path().to_owned();
        if uri.authority().is_some()
            || uri.scheme().is_some()
            || uri.query().is_some()
            || !allowed(req.method().as_str(), &path)
        {
            return error(404);
        }
        let Ok(_permit) = self.requests.try_acquire() else {
            return error(503);
        };
        let health = path == "/health";
        let target = if health { INFO } else { &path };
        let mut call = self.client.request(
            req.method().clone(),
            format!("http://127.0.0.1:{}{}", self.port, target),
        );
        if req.method() == "POST" {
            if path != "/public/register" {
                let Some(auth) = req.headers().get("authorization") else {
                    return error(401);
                };
                if !auth.as_bytes().starts_with(b"Bearer ") || auth.len() > 256 {
                    return error(401);
                }
                call = call.header("authorization", auth.clone());
            }
            let limit = if path == "/public/submit" {
                2_000_000
            } else {
                16_384
            };
            let Ok(body) = Limited::new(req.into_body(), limit).collect().await else {
                return error(413);
            };
            let data = body.to_bytes();
            if !matches!(
                serde_json::from_slice::<serde_json::Value>(&data),
                Ok(serde_json::Value::Object(_))
            ) {
                return error(400);
            }
            if path == "/public/register" {
                let mut window = self.registrations.lock().unwrap();
                if window.0.elapsed() >= Duration::from_secs(60) {
                    *window = (Instant::now(), 0)
                }
                if window.1 >= 30 {
                    return error(429);
                }
                window.1 += 1;
            }
            call = call.header("content-type", "application/json").body(data);
        }
        let Ok(mut upstream) = call.send().await else {
            return error(502);
        };
        let status = upstream.status();
        if status.is_redirection() || status.is_server_error() {
            return error(502);
        }
        let mut data = Vec::new();
        loop {
            match upstream.chunk().await {
                Ok(Some(chunk)) if data.len() + chunk.len() <= 4 * 1024 * 1024 => {
                    data.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return error(502),
            }
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&data) else {
            return error(502);
        };
        if health {
            if !status.is_success()
                || value["protocol"] != "leftafewthingsout-public-node-v1"
                || value["ok"] != true
            {
                return error(503);
            }
            return reply(200, r#"{"ok":true,"scope":"public"}"#);
        }
        reply(status.as_u16(), data)
    }
}
// The upstream example asserts on unexpected input. A public receiver must
// reject malformed streams without panicking or involving the HTTP hub.
async fn ping(conn: Connection) {
    let Ok((mut tx, mut rx)) = conn.accept_bi().await else {
        return;
    };
    if matches!(rx.read_to_end(4).await, Ok(data) if data == b"PING")
        && tx.write_all(b"PONG").await.is_ok()
        && tx.finish().is_ok()
    {
        conn.closed().await;
    }
}

async fn session(conn: Connection, gateway: Arc<Gateway>) {
    if conn.alpn() == iroh_ping::ALPN {
        let _ = timeout(Duration::from_secs(5), ping(conn)).await;
        return;
    }
    let dumb = conn.alpn() == DUMB;
    loop {
        let Ok(Ok((send, mut recv))) = timeout(Duration::from_secs(30), conn.accept_bi()).await
        else {
            break;
        };
        let result = timeout(Duration::from_secs(20), async {
            if dumb {
                let mut hello = [0; 5];
                if recv.read_exact(&mut hello).await.is_err() || &hello != b"hello" {
                    return false;
                }
            }
            let service =
                service_fn(|req| async { Ok::<_, Infallible>(gateway.handle(req).await) });
            http1::Builder::new()
                .half_close(true)
                .keep_alive(false)
                .max_buf_size(32768)
                .serve_connection(TokioIo::new(tokio::io::join(recv, send)), service)
                .await
                .is_ok()
        })
        .await;
        if !matches!(result, Ok(true)) {
            break;
        }
        if dumb {
            let _ = timeout(Duration::from_secs(5), conn.closed()).await;
            break;
        }
    }
}
fn identity(dir: &Path) -> io::Result<SecretKey> {
    let file = dir.join("public-gateway.key");
    match fs::read_to_string(&file) {
        Ok(s) => s
            .trim()
            .parse()
            .map_err(|_| io::Error::other("invalid gateway key")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            let mut options = fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut f = options.open(file)?;
            writeln!(f, "{}", data_encoding::HEXLOWER.encode(&key.to_bytes()))?;
            f.sync_all()?;
            Ok(key)
        }
        Err(e) => Err(e),
    }
}
type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

/// Choose local discovery explicitly, since it advertises the endpoint on the LAN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpNetwork {
    Internet,
    InternetAndLan,
    LocalDiscovery,
}

impl IpNetwork {
    pub async fn bind(self, key: SecretKey, alpns: Vec<Vec<u8>>) -> ResultBox<Endpoint> {
        use iroh::endpoint::{presets, NetReportConfig, PortmapperConfig};
        let mut builder = Endpoint::builder(presets::N0).secret_key(key).alpns(alpns);
        if self == Self::LocalDiscovery {
            builder = builder
                .clear_relay_transports()
                .clear_address_lookup()
                .portmapper_config(PortmapperConfig::Disabled)
                .net_report_config(NetReportConfig::minimal());
        }
        if self != Self::Internet {
            builder =
                builder.address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder());
        }
        Ok(builder.bind().await?)
    }

    /// For clients embedding the Rust library, including Android and iOS.
    /// This makes a read-only request without files, a loopback listener or registration.
    pub async fn probe(self, ticket: &str) -> ResultBox<serde_json::Value> {
        let addr = parse_invite(ticket, self == Self::LocalDiscovery)?;
        let ep = self.bind(SecretKey::generate(), vec![]).await?;
        probe_once(ep, addr).await
    }
}

fn parse_invite(raw: &str, isolated: bool) -> ResultBox<iroh::EndpointAddr> {
    if raw.len() > 16384 {
        return Err("oversize endpoint ticket".into());
    }
    let ticket: EndpointTicket = raw.trim().parse().map_err(|_| "invalid endpoint ticket")?;
    Ok(advertised(ticket.into(), isolated))
}

async fn probe_once(ep: Endpoint, addr: iroh::EndpointAddr) -> ResultBox<serde_json::Value> {
    let result = timeout(Duration::from_secs(90), check(&ep, addr)).await;
    ep.close().await;
    result?
}

// Quickstart ping confirms transport. Check the actual hub as a second step.
pub async fn check(ep: &Endpoint, addr: iroh::EndpointAddr) -> ResultBox<serde_json::Value> {
    let rtt = iroh_ping::Ping::new()
        .ping(ep, addr.clone())
        .await
        .map_err(|e| io::Error::other(format!("Iroh ping failed: {e}")))?;
    eprintln!("Iroh ping took {rtt:?}");
    let conn = ep.connect(addr, NATIVE).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(b"GET /public/info HTTP/1.1\r\nHost: public\r\nConnection: close\r\n\r\n")
        .await?;
    send.finish()?;
    let msg = recv.read_to_end(5_000_000).await?;
    conn.close(0u8.into(), b"done");
    // Our gateway always replies with one fixed-size JSON body and closes.
    let (headers, body) = std::str::from_utf8(&msg)?
        .split_once("\r\n\r\n")
        .ok_or("missing HTTP response")?;
    if headers.split_whitespace().nth(1) != Some("200") {
        return Err("Iroh connected but the public hub is unavailable".into());
    }
    let info: serde_json::Value = serde_json::from_str(body)?;
    if info["ok"] != true || info["protocol"] != "leftafewthingsout-public-node-v1" {
        return Err("unexpected public hub protocol".into());
    }
    Ok(
        serde_json::json!({"protocol":info["protocol"],"public_queue_depth":info["public_queue_depth"],
        "current_fee_bps":info["economics"]["current_fee_bps"]}),
    )
}

fn advertised(mut addr: iroh::EndpointAddr, isolated: bool) -> iroh::EndpointAddr {
    addr.addrs.retain(|a| {
        if isolated {
            matches!(a, iroh::TransportAddr::Custom(_))
        } else {
            matches!(a, iroh::TransportAddr::Relay(_))
        }
    });
    addr
}

pub async fn run<F, Fut>(bind: F, isolated: bool) -> ResultBox<()>
where
    F: FnOnce(SecretKey, Vec<Vec<u8>>) -> Fut,
    Fut: std::future::Future<Output = ResultBox<Endpoint>>,
{
    let mut args = std::env::args().skip(1);
    let first = args
        .next()
        .ok_or("expected sender TICKET_FILE or receiver STATE_DIRECTORY [HUB_PORT]")?;
    if first == "sender" {
        let path = args.next().ok_or("expected ticket file path")?;
        let addr = parse_invite(&fs::read_to_string(path)?, isolated)?;
        let ep = bind(SecretKey::generate(), vec![]).await?;
        println!("{}", probe_once(ep, addr).await?);
        return Ok(());
    }
    let dir = std::path::PathBuf::from(if first == "receiver" {
        args.next().ok_or("expected state directory")?
    } else {
        first
    });
    let port = args
        .next()
        .unwrap_or_else(|| "7420".to_owned())
        .parse::<u16>()?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(&dir)?.mode() & 0o077 != 0 {
            return Err("use a dedicated mode 0700 directory".into());
        }
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("gateway.lock"))?;
    lock.try_lock()?;
    let gateway = Arc::new(Gateway::new(port));
    let endpoint = bind(
        identity(&dir)?,
        vec![NATIVE.to_vec(), DUMB.to_vec(), iroh_ping::ALPN.to_vec()],
    )
    .await?;
    if !isolated {
        timeout(Duration::from_secs(30), endpoint.online())
            .await
            .map_err(|_| "public relay unavailable")?;
    }
    let public = advertised(endpoint.addr(), isolated);
    if !isolated && public.relay_urls().next().is_none() {
        return Err("no public relay address available".into());
    }
    let ticket = EndpointTicket::new(public);
    for (name, contents) in [
        ("public.ticket", format!("{ticket}\n")),
        (
            "join.txt",
            format!("leftafewthingsout://connect?ticket={ticket}&label=Public%20Contributors\n"),
        ),
    ] {
        fs::write(dir.join("invite.tmp"), contents)?;
        fs::rename(dir.join("invite.tmp"), dir.join(name))?;
    }
    eprintln!("Public contributor gateway ready.");
    let capacity = Arc::new(Semaphore::new(64));
    loop {
        let incoming = tokio::select! {r=endpoint.accept()=>r,_=tokio::signal::ctrl_c()=>break};
        let Some(incoming) = incoming else { break };
        let Ok(permit) = capacity.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let Ok(accepting) = incoming.accept() else {
            continue;
        };
        let gateway = gateway.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Ok(Ok(conn)) = timeout(Duration::from_secs(10), accepting).await {
                session(conn, gateway).await
            }
        });
    }
    endpoint.close().await;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_invites_never_publish_lan_addresses_or_mix_networks() {
        let addr = iroh::EndpointAddr::new(SecretKey::generate().public())
            .with_ip_addr("192.168.1.42:3210".parse().unwrap())
            .with_ip_addr("[2001:db8::1]:3210".parse().unwrap())
            .with_relay_url("https://relay.example.org".parse().unwrap());
        let public = advertised(addr.clone(), false);
        assert_eq!(public.id, addr.id);
        assert_eq!(public.addrs.len(), 1);
        assert_eq!(public.relay_urls().count(), 1);
        assert!(advertised(addr, true).addrs.is_empty());
    }

    #[test]
    fn contributor_only() {
        for path in [
            "/public/queue/sync",
            "/public/settle",
            "/public/submissions",
            "/heartbeat",
            "/work/lease",
            "/hit",
            "/hits",
            "/public/node/pub_123456789abc/../settle",
            "/public/%73ettle",
            "/control",
            "/",
        ] {
            for method in ["GET", "POST", "CONNECT"] {
                assert!(!allowed(method, path))
            }
        }
        assert!(allowed("GET", "/public/node/pub_0123456789ab"));
        for path in ["/public/register", "/public/lease", "/public/submit"] {
            assert!(allowed("POST", path));
            assert!(!allowed("GET", path));
        }
    }
}
