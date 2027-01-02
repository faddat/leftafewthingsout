use iroh::{
    endpoint::{presets, NetReportConfig, PortmapperConfig},
    Endpoint, EndpointAddr, SecretKey,
};
use iroh_tickets::endpoint::EndpointTicket;
use public_iroh::{
    connect_public_with_backoff, public_gateway_alpns, serve_http1_stream, serve_public_connection,
    sha256_hex, status_with_options, BackoffPolicy, GatewayManifest, PublicGateway,
    UpstreamRequest, UpstreamResponse, DEFAULT_FEE_BPS, FEE_RECIPIENT, PRIVATE_CONTROL_ALPN,
    PROTOCOL_VERSION, PUBLIC_ALPN_STR,
};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    request_id: Option<String>,
    authorization: Option<String>,
}

fn mock_hub_response(method: &str, path: &str) -> (u16, String) {
    match (method, path) {
        ("GET", "/public/info") => (
            200,
            serde_json::json!({
                "ok": true,
                "protocol": PROTOCOL_VERSION,
                "public_queue_depth": 7,
                "economics": {
                    "current_fee_bps": DEFAULT_FEE_BPS,
                    "fee_recipient": FEE_RECIPIENT,
                }
            })
            .to_string(),
        ),
        ("POST", "/public/register") => (
            200,
            r#"{"ok":true,"node_id":"pub_0123456789ab"}"#.to_owned(),
        ),
        ("POST", "/public/lease") => (200, r#"{"ok":true,"lease_id":"lease_1"}"#.to_owned()),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    }
}

struct MockHub {
    port: u16,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHub {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock hub");
        let port = listener.local_addr().expect("mock hub addr").port();
        listener
            .set_nonblocking(true)
            .expect("nonblocking mock hub");

        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_bg = recorded.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let rec = recorded_bg.clone();
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            handle_mock_hub_conn(&mut stream, &rec);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            recorded,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.recorded.lock().expect("lock recorded").clone()
    }
}

impl Drop for MockHub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_mock_hub_conn(
    stream: &mut TcpStream,
    recorded: &Arc<Mutex<Vec<RecordedRequest>>>,
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone tcp stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();

    let mut headers = HashMap::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let lower = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if lower == "content-length" {
                content_len = val.parse::<usize>().unwrap_or(0);
            }
            headers.insert(lower, val);
        }
    }
    if content_len > 0 {
        let mut body_buf = vec![0u8; content_len];
        let _ = reader.read_exact(&mut body_buf);
    }

    recorded.lock().expect("lock recorded").push(RecordedRequest {
        method: method.clone(),
        path: path.clone(),
        request_id: headers.get("x-request-id").cloned(),
        authorization: headers.get("authorization").cloned(),
    });

    let (code, body) = mock_hub_response(&method, &path);
    let reason = if code == 200 { "OK" } else { "Not Found" };
    let response = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

async fn send_over_proxy(
    gateway: Arc<PublicGateway>,
    raw_request: &str,
) -> (u16, HashMap<String, String>, String) {
    let (mut client_io, server_io) = tokio::io::duplex(65536);
    let server = tokio::spawn(async move {
        let _ = serve_http1_stream(server_io, gateway).await;
    });

    client_io
        .write_all(raw_request.as_bytes())
        .await
        .expect("write request");
    client_io.shutdown().await.expect("shutdown write");

    let mut raw_resp = Vec::new();
    client_io
        .read_to_end(&mut raw_resp)
        .await
        .expect("read response");
    let _ = server.await;

    let text = String::from_utf8(raw_resp).expect("utf8 http response");
    let (head, body) = text.split_once("\r\n\r\n").expect("http header separator");
    let mut lines = head.lines();
    let status_line = lines.next().expect("status line");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse::<u16>()
        .expect("numeric status");

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    (status, headers, body.to_owned())
}

fn loopback_tcp_permitted() -> bool {
    let probe = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(l) => l,
        Err(err) if err.kind() == ErrorKind::PermissionDenied && std::env::var("CI").is_err() => {
            eprintln!("skipping live loopback TCP check in restricted sandbox: {err}");
            return false;
        }
        Err(err) => panic!("loopback TCP bind failed unexpectedly: {err}"),
    };
    let port = probe.local_addr().expect("probe addr").port();
    match TcpStream::connect(("127.0.0.1", port)) {
        Ok(stream) => {
            drop(stream);
            drop(probe);
            true
        }
        Err(err) if err.kind() == ErrorKind::PermissionDenied && std::env::var("CI").is_err() => {
            eprintln!("skipping live loopback TCP check in restricted sandbox: {err}");
            false
        }
        Err(err) => panic!("loopback TCP connect failed unexpectedly: {err}"),
    }
}

#[tokio::test]
async fn loopback_http_proxy_propagates_request_id_and_refuses_private_paths() {
    let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_handler = recorded.clone();
    let gateway = Arc::new(PublicGateway::with_upstream_handler(
        move |req: UpstreamRequest| {
            let rec = recorded_handler.clone();
            async move {
                rec.lock().expect("lock recorded").push(RecordedRequest {
                    method: req.method.clone(),
                    path: req.path.clone(),
                    request_id: Some(req.request_id.clone()),
                    authorization: req.authorization.clone(),
                });
                let (status, body) = mock_hub_response(&req.method, &req.path);
                Ok(UpstreamResponse {
                    status,
                    body: body.into_bytes(),
                })
            }
        },
    ));

    // 1. /health propagates caller X-Request-Id and scopes response to public.
    let (status, headers, body) = send_over_proxy(
        gateway.clone(),
        "GET /health HTTP/1.1\r\nHost: public\r\nX-Request-Id: trace-health-1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("x-request-id").map(String::as_str),
        Some("trace-health-1")
    );
    assert_eq!(body, r#"{"ok":true,"scope":"public"}"#);

    // 2. /public/info without X-Request-Id generates one and forwards it to upstream.
    let (status, headers, body) = send_over_proxy(
        gateway.clone(),
        "GET /public/info HTTP/1.1\r\nHost: public\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    let generated_id = headers
        .get("x-request-id")
        .expect("generated x-request-id")
        .clone();
    assert!(generated_id.starts_with("req-"));
    let parsed_info: serde_json::Value = serde_json::from_str(&body).expect("json body");
    assert_eq!(parsed_info["protocol"], PROTOCOL_VERSION);
    assert_eq!(parsed_info["economics"]["current_fee_bps"], DEFAULT_FEE_BPS);

    // 3. POST /public/register forwards JSON and X-Request-Id.
    let reg_body = r#"{"handle":"alice"}"#;
    let reg_req = format!(
        "POST /public/register HTTP/1.1\r\nHost: public\r\nX-Request-Id: reg-42\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reg_body}",
        reg_body.len()
    );
    let (status, headers, _) = send_over_proxy(gateway.clone(), &reg_req).await;
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("x-request-id").map(String::as_str),
        Some("reg-42")
    );

    // 4. POST /public/lease rejects missing bearer token with 401 and echoes X-Request-Id.
    let lease_body = r#"{"worker":"w1"}"#;
    let unauth_lease = format!(
        "POST /public/lease HTTP/1.1\r\nHost: public\r\nX-Request-Id: lease-unauth\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{lease_body}",
        lease_body.len()
    );
    let (status, headers, _) = send_over_proxy(gateway.clone(), &unauth_lease).await;
    assert_eq!(status, 401);
    assert_eq!(
        headers.get("x-request-id").map(String::as_str),
        Some("lease-unauth")
    );

    // 5. POST /public/lease with bearer token succeeds and propagates both headers.
    let auth_lease = format!(
        "POST /public/lease HTTP/1.1\r\nHost: public\r\nAuthorization: Bearer pub_tok_123\r\nX-Request-Id: lease-ok\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{lease_body}",
        lease_body.len()
    );
    let (status, headers, _) = send_over_proxy(gateway.clone(), &auth_lease).await;
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("x-request-id").map(String::as_str),
        Some("lease-ok")
    );

    // 6. Non-public paths and query strings are refused with 404 and never reach upstream.
    for forbidden in [
        "GET /public/settle HTTP/1.1\r\nHost: public\r\nX-Request-Id: bad-1\r\nConnection: close\r\n\r\n",
        "POST /control HTTP/1.1\r\nHost: public\r\nX-Request-Id: bad-2\r\nConnection: close\r\n\r\n",
        "GET /heartbeat HTTP/1.1\r\nHost: public\r\nX-Request-Id: bad-3\r\nConnection: close\r\n\r\n",
        "GET /public/info?debug=1 HTTP/1.1\r\nHost: public\r\nX-Request-Id: bad-4\r\nConnection: close\r\n\r\n",
    ] {
        let (status, headers, _) = send_over_proxy(gateway.clone(), forbidden).await;
        assert_eq!(status, 404);
        assert!(headers.contains_key("x-request-id"));
    }

    // Verify upstream saw only the 4 permitted calls, with exact methods and X-Request-Id propagation.
    let seen = recorded.lock().expect("lock recorded");
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/public/info");
    assert_eq!(seen[0].request_id.as_deref(), Some("trace-health-1"));
    assert_eq!(seen[1].method, "GET");
    assert_eq!(seen[1].path, "/public/info");
    assert_eq!(seen[1].request_id.as_deref(), Some(generated_id.as_str()));
    assert_eq!(seen[2].method, "POST");
    assert_eq!(seen[2].path, "/public/register");
    assert_eq!(seen[2].request_id.as_deref(), Some("reg-42"));
    assert_eq!(seen[3].method, "POST");
    assert_eq!(seen[3].path, "/public/lease");
    assert_eq!(seen[3].request_id.as_deref(), Some("lease-ok"));
    assert_eq!(seen[3].authorization.as_deref(), Some("Bearer pub_tok_123"));
}

#[tokio::test]
async fn loopback_tcp_http_proxy_end_to_end() {
    if !loopback_tcp_permitted() {
        return;
    }
    let hub = MockHub::start();

    let gateway = Arc::new(PublicGateway::new(hub.port).expect("create gateway"));
    let (status, headers, body) = send_over_proxy(
        gateway.clone(),
        "GET /public/info HTTP/1.1\r\nHost: public\r\nX-Request-Id: tcp-e2e-1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("x-request-id").map(String::as_str),
        Some("tcp-e2e-1")
    );
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("json body");
    assert_eq!(parsed["protocol"], PROTOCOL_VERSION);
    assert_eq!(parsed["economics"]["current_fee_bps"], DEFAULT_FEE_BPS);

    let requests = hub.requests();
    assert!(requests.iter().any(|r| {
        r.method == "GET"
            && r.path == "/public/info"
            && r.request_id.as_deref() == Some("tcp-e2e-1")
    }));
}

async fn try_bind_offline_endpoint(key: SecretKey, alpns: Vec<Vec<u8>>) -> Option<Endpoint> {
    match Endpoint::builder(presets::N0)
        .secret_key(key)
        .alpns(alpns)
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .bind()
        .await
    {
        Ok(ep) => Some(ep),
        Err(err) => {
            let msg = format!("{err:?}");
            if std::env::var("CI").is_err()
                && (msg.contains("Operation not permitted") || msg.contains("PermissionDenied"))
            {
                eprintln!("skipping live Iroh loopback check in restricted sandbox: {err}");
                None
            } else {
                panic!("bind local iroh endpoint failed unexpectedly: {err:?}");
            }
        }
    }
}

fn loopback_addr_for(ep: &Endpoint) -> EndpointAddr {
    let sockets = ep.bound_sockets();
    let local_sock = sockets
        .iter()
        .find(|s| s.is_ipv4())
        .map(|s| SocketAddr::from(([127, 0, 0, 1], s.port())))
        .or_else(|| {
            sockets
                .iter()
                .find(|s| s.is_ipv6())
                .map(|s| SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], s.port())))
        })
        .expect("endpoint bound at least one UDP socket");
    EndpointAddr::new(ep.id()).with_ip_addr(local_sock)
}

#[tokio::test]
async fn loopback_iroh_gateway_enforces_alpn_and_surfaces_transport_diagnostics() {
    let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_handler = recorded.clone();
    let gateway = Arc::new(PublicGateway::with_upstream_handler(
        move |req: UpstreamRequest| {
            let rec = recorded_handler.clone();
            async move {
                rec.lock().expect("lock recorded").push(RecordedRequest {
                    method: req.method.clone(),
                    path: req.path.clone(),
                    request_id: Some(req.request_id.clone()),
                    authorization: req.authorization.clone(),
                });
                let (status, body) = mock_hub_response(&req.method, &req.path);
                Ok(UpstreamResponse {
                    status,
                    body: body.into_bytes(),
                })
            }
        },
    ));

    let Some(server_ep) =
        try_bind_offline_endpoint(SecretKey::generate(), public_gateway_alpns()).await
    else {
        return;
    };
    let Some(client_ep) = try_bind_offline_endpoint(SecretKey::generate(), vec![]).await else {
        server_ep.close().await;
        return;
    };
    let server_addr = loopback_addr_for(&server_ep);

    let accept_ep = server_ep.clone();
    let accept_gw = gateway.clone();
    let server_task = tokio::spawn(async move {
        while let Some(incoming) = accept_ep.accept().await {
            let Ok(accepting) = incoming.accept() else {
                continue;
            };
            let gw = accept_gw.clone();
            tokio::spawn(async move {
                if let Ok(conn) = accepting.await {
                    serve_public_connection(conn, gw).await;
                }
            });
        }
    });

    let fast_policy = BackoffPolicy {
        initial_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(50),
        max_attempts: 2,
        factor: 2,
    };

    // Public client helper refuses to dial private control ALPN before touching network.
    let err = connect_public_with_backoff(
        &client_ep,
        server_addr.clone(),
        PRIVATE_CONTROL_ALPN,
        fast_policy,
    )
    .await
    .expect_err("must refuse private control ALPN");
    assert!(err.to_string().contains("private control ALPN"));

    // Even a raw QUIC dial with PRIVATE_CONTROL_ALPN is rejected by the gateway.
    assert!(client_ep
        .connect(server_addr.clone(), PRIVATE_CONTROL_ALPN)
        .await
        .is_err());

    // End-to-end status over loopback Iroh (`lafto/public/v1` + ping + HTTP proxy).
    let status = status_with_options(&client_ep, server_addr, false, fast_policy)
        .await
        .expect("status over loopback iroh");

    assert_eq!(status["ok"], true);
    assert_eq!(status["hub"]["protocol"], PROTOCOL_VERSION);
    assert_eq!(status["hub"]["public_queue_depth"], 7);
    assert_eq!(status["hub"]["current_fee_bps"], DEFAULT_FEE_BPS);
    assert_eq!(status["transport"]["path_kind"], "direct_udp");
    assert_eq!(status["transport"]["direct_udp"], true);
    assert_eq!(status["transport"]["relay"], false);
    assert_eq!(status["transport"]["mdns_enabled"], false);
    assert_eq!(status["transport"]["selected_alpn"], PUBLIC_ALPN_STR);
    assert!(status["transport"]["rtt_ms"].as_u64().is_some());
    assert!(
        status["transport"]["ipv4"] == true || status["transport"]["ipv6"] == true,
        "expected IPv4 or IPv6 socket reporting: {status}"
    );
    assert!(status["transport"]["open_paths"].as_u64().unwrap_or(0) >= 1);

    let req_id = status["request_id"].as_str().expect("status request_id");
    {
        let seen = recorded.lock().expect("lock recorded");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].path, "/public/info");
        assert_eq!(seen[0].request_id.as_deref(), Some(req_id));
    }

    client_ep.close().await;
    server_ep.close().await;
    server_task.abort();
}

#[test]
fn doctor_cli_and_signed_manifest_end_to_end() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "public-iroh-it-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp state dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700 dir");
    }

    let key = SecretKey::generate();
    let secret_hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
    let key_path = dir.join("public-gateway.key");
    fs::write(&key_path, format!("{secret_hex}\n")).expect("write key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600 key");
    }

    let addr = EndpointAddr::new(key.public())
        .with_relay_url("https://relay.example.org".parse().expect("valid url"));
    let ticket_str = EndpointTicket::new(addr).to_string();
    let ticket_path = dir.join("public.ticket");
    fs::write(&ticket_path, format!("{ticket_str}\n")).expect("write ticket");

    let manifest =
        GatewayManifest::build_signed(&key, &ticket_str, "0.1.0", 1_750_000_000).expect("manifest");
    let manifest_json = manifest.to_json_string().expect("manifest json");
    fs::write(dir.join("manifest.json"), &manifest_json).expect("write manifest");

    let loaded = GatewayManifest::from_json_str(&manifest_json).expect("parse manifest");
    loaded
        .verify(Some(&ticket_str), Some("0.1.0"))
        .expect("verify manifest");
    assert_eq!(loaded.fee_bps, DEFAULT_FEE_BPS);
    assert_eq!(loaded.fee_recipient, FEE_RECIPIENT);

    let output = Command::new(env!("CARGO_BIN_EXE_public-iroh"))
        .arg("doctor")
        .arg(&dir)
        .arg("--port")
        .arg("0")
        .output()
        .expect("run public-iroh doctor");

    assert!(
        output.status.success(),
        "doctor failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(!stdout.contains(&secret_hex) && !stderr.contains(&secret_hex));
    assert!(!stdout.contains(&ticket_str) && !stderr.contains(&ticket_str));
    assert!(stdout.contains(&sha256_hex(ticket_str.as_bytes())));

    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("doctor JSON");
    assert_eq!(parsed["ok"], true);

    let _ = fs::remove_dir_all(&dir);
}
