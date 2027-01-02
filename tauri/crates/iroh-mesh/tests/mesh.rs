//! End-to-end: a fake HTTP/1.0 hub behind `serve_gateway`, reached by `http_request` over
//! both wire modes, plus the TCP tunnel (`connect-tcp` equivalent) exercised by a plain
//! TCP client. Everything runs over loopback UDP with the relay-less `Minimal` preset.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use iroh::{endpoint::presets, Endpoint, SecretKey};
use iroh_mesh::http::{http_request, http_request_on, IrohHttpRequest, WireMode};
use iroh_mesh::node::MeshNode;
use iroh_mesh::ticket::{loopback_ticket, parse_ticket};
use iroh_mesh::tunnel::{serve_gateway, TcpTunnel};
use iroh_mesh::{DUMBPIPE_ALPN, DUMBPIPE_HANDSHAKE, LAFTO_HUB_ALPN};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// The Python hub's behaviour: read one request, answer, close the connection.
async fn spawn_fake_hub() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // read until end of headers + any content-length body
                loop {
                    match tcp.read(&mut chunk).await {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                                let len = head
                                    .lines()
                                    .find_map(|l| {
                                        l.split_once(':')
                                            .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                            .map(|(_, v)| v.trim().parse::<usize>().unwrap_or(0))
                                    })
                                    .unwrap_or(0);
                                if buf.len() >= pos + 4 + len {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let first = String::from_utf8_lossy(&buf).lines().next().unwrap_or("").to_string();
                let body = format!("{{\"ok\":true,\"request\":\"{first}\",\"bytes\":{}}}", buf.len());
                let resp = format!(
                    "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = tcp.write_all(resp.as_bytes()).await;
                let _ = tcp.shutdown().await;
            });
        }
    });
    addr
}

/// Pick the loopback address that matches the family of a bound UDP socket.
fn loopback_of(bound: &SocketAddr) -> SocketAddr {
    let ip = if bound.is_ipv4() { IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) } else { IpAddr::V6(std::net::Ipv6Addr::LOCALHOST) };
    SocketAddr::new(ip, bound.port())
}

async fn bind_minimal(secret: SecretKey, alpns: Vec<Vec<u8>>) -> Endpoint {
    Endpoint::builder(presets::Minimal).secret_key(secret).alpns(alpns).bind().await.unwrap()
}

async fn spawn_gateway(hub: SocketAddr) -> (Endpoint, iroh_tickets::endpoint::EndpointTicket, CancellationToken) {
    let gateway = bind_minimal(SecretKey::generate(), vec![LAFTO_HUB_ALPN.to_vec(), DUMBPIPE_ALPN.to_vec()]).await;
    let bound = gateway.bound_sockets();
    let ticket = loopback_ticket(gateway.id(), loopback_of(bound.first().expect("bound socket")));
    let token = CancellationToken::new();
    let gw = gateway.clone();
    let target = format!("127.0.0.1:{}", hub.port());
    let t = token.clone();
    tokio::spawn(async move { serve_gateway(gw, &target, t).await.unwrap() });
    (gateway, ticket, token)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_over_iroh_in_both_wire_modes_against_a_gateway() {
    let hub = spawn_fake_hub().await;
    let (gateway, ticket, token) = spawn_gateway(hub).await;
    // sanity: the string form round-trips through the strict parser
    assert_eq!(parse_ticket(&ticket.to_string()).unwrap().endpoint_addr().id, gateway.id());

    let client = bind_minimal(SecretKey::generate(), vec![]).await;

    let lafto = http_request(&client, &ticket, &IrohHttpRequest::get("/health"), WireMode::Lafto, Duration::from_secs(10))
        .await
        .expect("lafto-mode request");
    assert_eq!(lafto.status, 200);
    assert_eq!(lafto.alpn, "/lafto/hub/1");
    let v: serde_json::Value = lafto.json().unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["request"], "GET /health HTTP/1.1");

    let dumb = http_request(&client, &ticket, &IrohHttpRequest::get("/public/info"), WireMode::Dumbpipe, Duration::from_secs(10))
        .await
        .expect("dumbpipe-mode request (hello handshake)");
    assert_eq!(dumb.status, 200);
    assert_eq!(dumb.alpn, "DUMBPIPEV0");
    let v: serde_json::Value = dumb.json().unwrap();
    assert_eq!(v["request"], "GET /public/info HTTP/1.1");
    // the handshake must not leak into the HTTP request seen by the hub
    assert!(!dumb.text().contains("hello"));

    // POST with a JSON body and bearer header, many streams over one connection (lafto mode)
    let conn = client.connect(ticket.endpoint_addr().clone(), LAFTO_HUB_ALPN).await.unwrap();
    for i in 0..5 {
        let req = IrohHttpRequest::json("POST", "/public/submit", &serde_json::json!({"i": i, "lean_code": "theorem main := by trivial"}))
            .bearer("lafto_test_token");
        let r = http_request_on(&conn, &req, WireMode::Lafto, Duration::from_secs(10)).await.unwrap();
        let v: serde_json::Value = r.json().unwrap();
        assert_eq!(v["request"], "POST /public/submit HTTP/1.1");
        assert!(v["bytes"].as_u64().unwrap() > 50, "hub must have received the JSON body");
    }
    conn.close(0u8.into(), b"done");

    gateway.close().await;
    client.close().await;
    token.cancel();
}

/// One plain HTTP/1.1 GET over a loopback TCP socket, read to EOF with a timeout.
async fn plain_http_roundtrip(local: SocketAddr, target: &str) -> Vec<u8> {
    let mut tcp = TcpStream::connect(local).await.unwrap();
    tcp.write_all(format!("GET {target} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut resp = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), tcp.read_to_end(&mut resp))
        .await
        .expect("response must arrive before the tunnel times out")
        .unwrap();
    resp
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tcp_tunnel_connects_a_plain_tcp_client_through_the_mesh() {
    let hub = spawn_fake_hub().await;
    let (gateway, ticket, token) = spawn_gateway(hub).await;
    let client = bind_minimal(SecretKey::generate(), vec![]).await;

    for (mode, path) in [(WireMode::Dumbpipe, "/health"), (WireMode::Lafto, "/public/leaderboard")] {
        let tunnel = TcpTunnel::bind(client.clone(), &ticket, "127.0.0.1:0", mode).await.expect("tunnel binds");
        let local = tunnel.local_addr().unwrap();
        assert!(local.ip().is_loopback());
        let tunnel_token = CancellationToken::new();
        let t = tunnel_token.clone();
        tokio::spawn(async move {
            tunnel.serve(t).await.unwrap();
        });

        // Two sessions through the same tunnel: it must survive more than one connection.
        for suffix in ["", "?again=1"] {
            let resp = plain_http_roundtrip(local, &format!("{path}{suffix}")).await;
            let text = String::from_utf8_lossy(&resp);
            assert!(text.starts_with("HTTP/1.0 200 OK"), "{text}");
            assert!(text.contains(&format!("\"request\":\"GET {path}{suffix} HTTP/1.1\"")), "{text}");
        }
        tunnel_token.cancel();
    }

    gateway.close().await;
    client.close().await;
    token.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gateway_rejects_a_bad_dumbpipe_handshake() {
    let hub = spawn_fake_hub().await;
    let (gateway, ticket, token) = spawn_gateway(hub).await;
    let client = bind_minimal(SecretKey::generate(), vec![]).await;
    let conn = client.connect(ticket.endpoint_addr().clone(), DUMBPIPE_ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"not-hello").await.unwrap();
    send.finish().unwrap();
    // gateway must drop the stream instead of forwarding garbage to the hub
    let r = tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(1024)).await;
    assert!(matches!(&r, Ok(Err(_))) || matches!(&r, Ok(Ok(v)) if v.is_empty()), "expected reset/empty, got {r:?}");

    conn.close(0u8.into(), b"done");
    gateway.close().await;
    client.close().await;
    token.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mesh_node_identity_is_stable_from_a_secret_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("id.key");
    let a = iroh_mesh::load_or_create_secret(Some(&path)).unwrap();
    let b = iroh_mesh::load_or_create_secret(Some(&path)).unwrap();
    assert_eq!(a.public(), b.public());
    let node = MeshNode::bind_client(b).await.unwrap();
    assert!(!node.bound_sockets().is_empty());
    node.close().await;
}

#[test]
fn handshake_constant_matches_dumbpipe() {
    assert_eq!(DUMBPIPE_HANDSHAKE.len(), 5);
    assert_eq!(&DUMBPIPE_HANDSHAKE, b"hello");
    assert_eq!(DUMBPIPE_ALPN, b"DUMBPIPEV0");
}
