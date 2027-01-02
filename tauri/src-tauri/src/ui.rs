//! Script-free UI rendered in Rust over the private `lts://` WebView protocol.
//!
//! Every page is plain HTML with links and forms — no JavaScript, no npm, no TypeScript.
//! Forms post on desktop (macOS / Windows / Linux deliver custom-protocol POST bodies) and
//! fall back to GET query strings on Android, where the WebView cannot intercept a POST body.
//! Work never starts on page load: start / remove actions go through an explicit form submit.
//! "Redirects" are meta-refresh pages, which every WebView engine honours for custom schemes.

use std::sync::Arc;

use serde_json::Value;
use tauri::http::{Request, Response};
use tauri::Manager;

use crate::llm::AuthMethod;
use crate::llm::{legacy_preset, LEGACY_PRESETS};
use crate::state::AppState;

pub const SCHEME_BASE: &str = if cfg!(any(target_os = "windows", target_os = "android")) { "http://lts.localhost" } else { "lts://localhost" };
const FORM_METHOD: &str = if cfg!(target_os = "android") { "get" } else { "post" };
const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

fn plain_response(status: tauri::http::StatusCode, body: &'static [u8]) -> Response<Vec<u8>> {
    let mut resp = Response::new(body.to_vec());
    *resp.status_mut() = status;
    resp
}

/// Entry point registered for the `lts://` scheme. GET renders, POST handles forms.
/// Generic over the runtime so the mock runtime can drive the handler in tests.
pub fn respond<R: tauri::Runtime>(app: &tauri::AppHandle<R>, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return plain_response(
            tauri::http::StatusCode::SERVICE_UNAVAILABLE,
            b"Starting application; reload shortly.",
        );
    };
    let method = request.method().as_str().to_ascii_uppercase();
    let uri = request.uri().clone();
    let path = uri.path().to_string();
    let mut fields: Vec<(String, String)> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    let content_type = request.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if method == "POST" {
        let body = request.body().clone();
        if content_type.starts_with("application/x-www-form-urlencoded") {
            fields.extend(url::form_urlencoded::parse(&body).into_owned());
        } else if content_type.starts_with("multipart/form-data") {
            fields.extend(parse_multipart(&content_type, &body));
        }
    }
    if !matches!(method.as_str(), "GET" | "POST" | "HEAD") {
        return plain_response(
            tauri::http::StatusCode::METHOD_NOT_ALLOWED,
            b"Method not allowed",
        );
    }
    // Desktop joins require a form POST; Android's custom protocol uses explicit GET forms.
    // HEAD and navigation/reload requests must never start gateway discovery.
    let blocked_join = path == "/iroh/join-public" &&
        (method == "HEAD" || (!cfg!(target_os = "android") && method != "POST"));
    // Path only — query strings may carry tickets or callback codes.
    log::info!("ui {method} {path}");
    let page = if blocked_join { redirect("/iroh/join-status") }
        else { route(state.inner(), app, &path, &fields) };
    let status = tauri::http::StatusCode::from_u16(page.status)
        .unwrap_or(tauri::http::StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(status)
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Content-Security-Policy", CSP)
        .header("Cache-Control", "no-store")
        .body(page.html.into_bytes())
        .unwrap_or_else(|err| {
            log::error!("ui response build failed: {err}");
            plain_response(
                tauri::http::StatusCode::INTERNAL_SERVER_ERROR,
                b"Internal UI response error",
            )
        })
}

/// Minimal multipart/form-data parser (text fields only; the UI never uploads files).
fn parse_multipart(content_type: &str, body: &[u8]) -> Vec<(String, String)> {
    let Some(boundary) = content_type.split("boundary=").nth(1).map(|b| b.trim().trim_matches('"').to_string()) else { return vec![] };
    let text = String::from_utf8_lossy(body);
    let mut out = Vec::new();
    for part in text.split(&format!("--{boundary}")) {
        let Some(head_end) = part.find("\r\n\r\n") else { continue };
        let (headers, value) = part.split_at(head_end);
        let Some(name) = headers.split("name=\"").nth(1).and_then(|r| r.split('"').next()) else { continue };
        out.push((name.to_string(), value.trim_start_matches("\r\n\r\n").trim_end_matches("\r\n").to_string()));
    }
    out
}

// ───────────────────────────── helpers ─────────────────────────────

pub struct Fields(Vec<(String, String)>);

impl Fields {
    /// Last occurrence wins (form body after query string).
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().rev().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
    }
    pub fn trimmed(&self, k: &str) -> String {
        self.get(k).unwrap_or("").trim().to_string()
    }
    pub fn flag(&self, k: &str) -> bool {
        self.get(k).is_some_and(|v| !matches!(v, "" | "0" | "off" | "false" | "no"))
    }
}

struct Page {
    status: u16,
    html: String,
}

fn html(status: u16, title: &str, body: String, nav_active: &str, refresh: Option<u32>) -> Page {
    Page { status, html: layout(title, &body, nav_active, refresh) }
}

/// Meta-refresh "redirect" (works for custom schemes on every engine).
fn redirect(to: &str) -> Page {
    let to = escape(to);
    Page {
        status: 200,
        html: format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"0; url={to}\"><title>LeftAFewThingsOut</title></head><body><p>Working… <a href=\"{to}\">Continue</a></p></body></html>"
        ),
    }
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

const STYLE: &str = "body{margin:0;background:#0b0f17;color:#e1e8f2;font:16px system-ui,-apple-system,Segoe UI,Roboto,sans-serif;line-height:1.5}main{max-width:1040px;margin:0 auto;padding:20px 22px 80px}h1{font-size:28px;margin:8px 0}h2{font-size:20px;margin:0 0 10px}h3{font-size:16px;margin:18px 0 6px}p{margin:8px 0}section{background:#151d2b;border:1px solid #293952;border-radius:12px;padding:20px 22px;margin:18px 0}nav.top{display:flex;flex-wrap:wrap;gap:8px;margin:12px 0 4px}nav.top a{background:#1b2637;color:#cdd8e8;text-decoration:none;padding:7px 13px;border-radius:8px;font-size:14px}nav.top a.active{background:#24486d;color:#fff}a.btn,button{display:inline-block;background:#24486d;color:#fff;text-decoration:none;padding:9px 16px;border-radius:7px;border:0;font:inherit;cursor:pointer}a.btn.danger{background:#7a2d2d}a.btn.ghost{background:#1b2637;color:#cdd8e8}button:hover,a.btn:hover{filter:brightness(1.15)}label{display:block;margin:10px 0 4px;font-size:14px;color:#a6b5ca}input[type=text],input[type=password],input[type=url],select,textarea{width:100%;box-sizing:border-box;background:#0b0f17;color:#e1e8f2;border:1px solid #293952;border-radius:7px;padding:9px 11px;font:inherit}textarea{min-height:84px;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:13px}.row{display:flex;flex-wrap:wrap;gap:10px;align-items:flex-end}.row>div{flex:1 1 200px}.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:12px}.kpi{background:#0f1623;border:1px solid #293952;border-radius:10px;padding:12px 14px;overflow-wrap:anywhere}.kpi b{display:block;font-size:22px}.kpi span{color:#a6b5ca;font-size:12px}table{width:100%;border-collapse:collapse;font-size:14px}th,td{text-align:left;padding:7px 8px;border-bottom:1px solid #1f2a3d;vertical-align:top}th{color:#a6b5ca;font-weight:600;font-size:12px;text-transform:uppercase;letter-spacing:.04em}td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}pre,.log{white-space:pre-wrap;overflow-wrap:anywhere;font:13px ui-monospace,SFMono-Regular,Menlo,monospace;background:#0b0f17;border:1px solid #1f2a3d;border-radius:8px;padding:12px;max-height:60vh;overflow:auto}.muted{color:#a6b5ca}.small{font-size:13px}.ok{color:#5dd39e}.warn{color:#f4b860}.bad{color:#ff7b72}.badge{display:inline-block;background:#1f2a3d;border-radius:5px;padding:1px 7px;font-size:12px;color:#cdd8e8;margin:1px 3px 1px 0;text-decoration:none}.notice{border-left:4px solid #5dd39e;background:#10251c;padding:10px 14px;border-radius:8px}.notice.bad{border-color:#ff7b72;background:#2a1414}footer{margin-top:36px;color:#94a3b8;font-size:12px;line-height:1.6;border-top:1px solid #1f2a3d;padding-top:14px}code{background:#0b0f17;border:1px solid #1f2a3d;border-radius:4px;padding:1px 5px;font-size:13px}.chk{display:flex;gap:8px;align-items:flex-start;margin:8px 0}.chk input{width:auto;margin-top:5px}.chk label{margin:0;color:#e1e8f2;font-size:15px}";

fn layout(title: &str, body: &str, active: &str, refresh: Option<u32>) -> String {
    let nav = [("status", "Status"), ("accounts", "Accounts"), ("models", "Models"), ("iroh", "Iroh"), ("hub", "Hub"), ("logs", "Logs"), ("fees", "Fees")];
    let links: Vec<String> = nav.iter().map(|(id, label)| format!("<a href=\"/{id}\"{}>{label}</a>", if *id == active { " class=\"active\"" } else { "" })).collect();
    let refresh_tag = refresh.map(|s| format!("<meta http-equiv=\"refresh\" content=\"{s}\">")).unwrap_or_default();
    let title = escape(title);
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title} · LeftAFewThingsOut</title>{refresh_tag}<style>{STYLE}</style></head><body><main>\
<h1>LeftAFewThingsOut</h1><p class=\"muted small\">Native Rust app · version {} · {} {} · {} Artificial Analysis models</p>\
<nav class=\"top\">{}</nav>\
{body}\
<footer><b>Security &amp; Ranking Note:</b> your provider credentials authenticate requests to model providers and are never sent to the LeftAFewThingsOut hub. Points-per-token Lean proofs, 0-token CPU/GPU counterexamples and hub leases are credited to your handle in the SHA-256 Proof-of-Useful-Math ledger. <b>Protocol fee: 10% of every verified proof's liquid points goes to the coordinator account <code>faddat</code> (@faddat); you keep 90%.</b> Transport: Iroh QUIC mesh (end-to-end encrypted) or LAN/https hub.</footer>\
</main></body></html>",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::catalog::model_count(),
        links.join("")
    )
}

fn flash(f: &Fields) -> String {
    match (f.trimmed("msg"), f.trimmed("err")) {
        (m, _) if !m.is_empty() => format!("<p class=\"notice\">{}</p>", escape(&m)),
        (_, e) if !e.is_empty() => format!("<p class=\"notice bad\">{}</p>", escape(&e)),
        _ => String::new(),
    }
}

/// Background tasks leave a notice on the shared hub settings; it wins over the query string.
fn flash_with(state: &AppState, f: &Fields) -> String {
    match state.take_notice() {
        Some((true, m)) => format!("<p class=\"notice\">{}</p>", escape(&m)),
        Some((false, e)) => format!("<p class=\"notice bad\">{}</p>", escape(&e)),
        None => flash(f),
    }
}

fn form_open(action: &str) -> String {
    format!("<form method=\"{FORM_METHOD}\" action=\"{action}\" enctype=\"application/x-www-form-urlencoded\">")
}

fn kpi(value: impl std::fmt::Display, label: &str) -> String {
    format!("<div class=\"kpi\"><b>{value}</b><span>{label}</span></div>")
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

pub fn fmt_u64(v: u64) -> String {
    let digits = v.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Points as the hub settles them: integers plain, otherwise up to 4 decimals without trailing
/// zeros (the fee is rounded half-even to 4 decimals, so `12.345` must not display as `12.3`).
fn fmt_pts(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    if (v - v.round()).abs() < 1e-9 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn fmt_time(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    format!("{:02}:{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60)
}

fn fmt_price(v: Option<f64>) -> String {
    v.map(|p| if p < 0.01 { format!("{p:.3}") } else { format!("{p:.2}") }).unwrap_or_else(|| "—".into())
}

fn wire_str(v: &str) -> &'static str {
    match v {
        "anthropic" => "anthropic",
        "gemini" => "gemini",
        _ => "openai_compat",
    }
}

/// Run a future to completion on Tauri's runtime from the synchronous protocol handler.
fn blocking<T: Send + 'static>(fut: impl std::future::Future<Output = T> + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    tauri::async_runtime::spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.recv_timeout(std::time::Duration::from_secs(20)).ok()
}

// ───────────────────────────── router ─────────────────────────────

fn route<R: tauri::Runtime>(state: &Arc<AppState>, app: &tauri::AppHandle<R>, path: &str, fields: &[(String, String)]) -> Page {
    let f = Fields(fields.to_vec());
    match path {
        "/" | "/status" => status_page(state, &f),
        // Kept from the first dashboard: a link that only pauses work.
        "/stop" => {
            crate::actions::stop_contribution(state);
            redirect("/status?msg=Contribution+stopped.")
        }
        "/start" => start_page(&f),
        "/start/do" => start_do(state, &f),
        "/accounts" => accounts_page(state, &f),
        "/accounts/models" => account_models_page(&f),
        "/accounts/add" => account_add_page(state, &f),
        "/accounts/add/do" => account_add_do(state, &f),
        "/accounts/toggle" => {
            let id = f.trimmed("id");
            state.accounts.edit(|p| {
                if let Some(a) = p.get(&id) {
                    let e = !a.enabled;
                    p.set_enabled(&id, e);
                }
            });
            redirect("/accounts")
        }
        "/accounts/remove" => {
            let id = f.trimmed("id");
            let name = state.accounts.snapshot().iter().find(|a| a.id == id).map(|a| a.label.clone()).unwrap_or_default();
            html(200, "Remove account", format!("<h2>Remove {}?</h2><p>The credential is deleted from the OS keychain.</p><p><a class=\"btn danger\" href=\"/accounts/remove/do?id={}\">Yes, remove</a> <a class=\"btn ghost\" href=\"/accounts\">Cancel</a></p>", escape(&name), enc(&id)), "accounts", None)
        }
        "/accounts/remove/do" => match state.accounts.remove(&f.trimmed("id")) {
            Ok(()) => redirect("/accounts?msg=Account+removed."),
            Err(e) => redirect(&format!("/accounts?err={}", enc(&e))),
        },
        "/accounts/oauth" => account_oauth_start(state, app, &f),
        "/accounts/oauth/paste" => {
            let callback = f.trimmed("callback");
            let accounts = state.accounts.clone();
            let hub = state.hub.clone();
            tauri::async_runtime::spawn(async move {
                let r = tokio::task::spawn_blocking(move || complete_oauth(&accounts, callback)).await.unwrap_or_else(|e| Err(e.to_string()));
                hub.set_notice(r.is_ok(), r.unwrap_or_else(|e| e));
            });
            html(200, "Sign in", "<h2>Completing sign-in…</h2><p class=\"muted\">Exchanging the code for a token and storing it in the OS keychain. This page refreshes itself.</p>".into(), "accounts", Some(3))
        }
        "/models" => models_page(&f),
        "/iroh" => iroh_page(state, &f),
        "/iroh/join-public" => public_join(state, &f),
        "/iroh/join-status" | "/progress" => public_join_page(state, &f),
        "/iroh/connect" => iroh_connect(state, &f),
        "/iroh/disconnect" => {
            state.mesh.stop_tunnel();
            redirect("/iroh?msg=Iroh+tunnel+closed.")
        }
        "/iroh/gateway" => iroh_gateway(state, &f),
        "/hub" => hub_page(state, &f),
        "/hub/save" => hub_save(state, &f),
        "/hub/register" => hub_register(state, &f),
        "/hub/unregister" => {
            let _ = state.clear_public_credentials();
            redirect("/hub?msg=Node+credentials+cleared.")
        }
        "/hub/refresh" => {
            state.mark_hub_dirty();
            redirect("/hub?msg=Refreshing+hub+data…")
        }
        "/logs" => logs_page(state, &f),
        "/fees" => fees_page(),
        _ => html(404, "Not found", "<h2>Not found</h2><p><a href=\"/status\">Back to status</a></p>".into(), "", None),
    }
}

// ───────────────────────────── status / start ─────────────────────────────

fn status_page(state: &Arc<AppState>, f: &Fields) -> Page {
    let snapshot = crate::actions::status_snapshot(state);
    let contribution = snapshot.contribution;
    let stats = snapshot.stats;
    let running = snapshot.running;
    let hunter = snapshot.hunter;
    let mesh = snapshot.mesh;
    let accounts = snapshot.accounts;
    let now = crate::accounts::now_ms();
    let active = snapshot.accounts_ready;

    let mut body = flash_with(state, f);
    body.push_str(&public_join_card(state));
    body.push_str("<div class=\"grid\">");
    body.push_str(&kpi(if running { "RUNNING" } else { "idle" }, "contribution"));
    body.push_str(&kpi(escape(&stats.as_ref().map(|s| s.scale.clone().unwrap_or_default()).unwrap_or_else(|| "—".into())), "scale"));
    body.push_str(&kpi(active, "accounts ready"));
    body.push_str(&kpi(crate::catalog::model_count(), "AA leaderboard models"));
    body.push_str(&kpi(format!("{} / {}", yes_no(mesh.connected), yes_no(mesh.online)), "Iroh tunnel / hub online"));
    body.push_str("</div><section><h2>Contribute</h2>");
    if let Some(s) = &stats {
        if s.running {
            if s.config.as_ref().is_some_and(|c| c.free_only) && s.llm_lanes == 0 {
                body.push_str("<p>$0 drafting stopped. Check your free account or quota and restart.</p>");
            } else if s.config.as_ref().is_some_and(|c| c.free_only) {
                body.push_str("<p class=\"ok\"><b>$0 online mode active</b> · Only eligible free routes are used. The provider receives your proof prompt; rate limits may pause drafting.</p>");
            }
            body.push_str("<div class=\"grid\">");
            body.push_str(&kpi(fmt_u64(s.llm_drafted), "Lean drafts"));
            body.push_str(&kpi(fmt_u64(s.llm_verified), "verified & submitted"));
            body.push_str(&kpi(fmt_u64(s.llm_tokens), "LLM tokens used"));
            body.push_str(&kpi(fmt_u64(s.cpu_tested), "CPU candidates tested"));
            body.push_str(&kpi(fmt_u64(s.gpu_tested), "GPU candidates tested"));
            body.push_str(&kpi(escape(&s.cpu_status), "CPU work"));
            body.push_str(&kpi(escape(&s.gpu_status), "GPU work"));
            body.push_str(&kpi(fmt_u64(s.hits), "hits confirmed"));
            body.push_str(&kpi(s.peers_online, "peers online"));
            body.push_str(&kpi(escape(&s.hub_status), "hub"));
            body.push_str("</div>");
            if let Some(h) = &s.last_hit {
                body.push_str(&format!("<p class=\"ok\">Last hit: <code>{}</code></p>", escape(h)));
            }
            if let Some(e) = &s.last_error {
                body.push_str(&format!("<p class=\"bad small\">Last error: {}</p>", escape(e)));
            }
            body.push_str("<p><a class=\"btn danger\" href=\"/stop\">Stop everything</a> <a class=\"btn ghost\" href=\"/logs\">View logs</a></p>");
        }
    }
    if !running {
        body.push_str("<p class=\"muted\">Not contributing. Pick a scale to start the CPU/GPU hunters and your multi-account LLM prover lanes.</p><p><a class=\"btn\" href=\"/start\">Start contributing…</a></p>");
    }
    body.push_str("</section><section><h2>Engines</h2><div class=\"grid\">");
    if let Some(h) = &hunter {
        body.push_str(&kpi(h.threads, "CPU hunter threads"));
        body.push_str(&kpi(format!("{}%", h.duty_cycle_pct), "duty cycle"));
        body.push_str(&kpi(escape(&crate::swarm::format_throughput(h.rate_per_sec)), "CPU rate"));
        body.push_str(&kpi(fmt_u64(h.tested), "tested this run"));
        body.push_str(&kpi(escape(&h.cursor_a000215), "a000215 cursor"));
        body.push_str(&kpi(escape(&h.cursor_a085053), "a085053 cursor"));
    } else {
        body.push_str("<p class=\"muted\">CPU hunter idle.</p>");
    }
    body.push_str(&kpi(escape(&snapshot.gpu_description), "GPU engine (wgpu, CPU-confirmed)"));
    body.push_str("</div>");
    if let Some(c) = &contribution {
        let lines = c.log.snapshot();
        if !lines.is_empty() {
            let recent: Vec<String> = lines.iter().rev().take(8).rev().map(|(t, l)| format!("{} {l}", fmt_time(*t))).collect();
            body.push_str(&format!("<h3>Recent activity</h3><div class=\"log\">{}</div>", escape(&recent.join("\n"))));
        }
    }
    body.push_str("</section><section><h2>Iroh mesh</h2>");
    body.push_str(&iroh_summary(&mesh));
    body.push_str("<p><a class=\"btn ghost\" href=\"/iroh\">Iroh settings</a></p></section><section><h2>Accounts</h2>");
    if accounts.is_empty() {
        body.push_str("<p class=\"muted\">No LLM accounts yet — add an API key or sign in with OpenRouter (1-tap PKCE).</p>");
    } else {
        body.push_str("<table><tr><th>Account</th><th>Provider</th><th>Model</th><th class=\"num\">Drafts</th><th class=\"num\">Verified</th><th>Status</th></tr>");
        for a in &accounts {
            let status = if !a.enabled { "<span class=\"muted\">disabled</span>" } else if a.cooldown_until_ms > now { "<span class=\"warn\">cooling down</span>" } else { "<span class=\"ok\">ready</span>" };
            body.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td class=\"small\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{status}</td></tr>",
                escape(&a.label),
                escape(&a.provider_name),
                escape(&a.model),
                a.drafted_count,
                a.verified_count
            ));
        }
        body.push_str("</table>");
    }
    body.push_str("<p><a class=\"btn\" href=\"/accounts\">Manage accounts</a> <a class=\"btn ghost\" href=\"/models\">Browse the leaderboard</a></p></section>");
    body.push_str(&format!(
        "<section><h2>Local configuration</h2><p>Data directory: <code>{}</code></p><p>Credential backend: <b>{}</b> ({})</p><p class=\"muted small\">Screening survivors require independent full verification before any credit is claimed.</p></section>",
        escape(&state.data_dir.display().to_string()),
        escape(state.secret_backend.kind),
        escape(&state.secret_backend.detail)
    ));
    html(200, "Status", body, "status", if running { Some(3) } else { None })
}

fn start_page(f: &Fields) -> Page {
    let selected = f.trimmed("scale");
    let options: String = crate::prover::SCALES.iter().map(|s| {
        let id = crate::prover::scale_id_str(s.id);
        format!("<option value=\"{id}\"{}>{} — {}</option>", if id == selected || (selected.is_empty() && s.id == crate::prover::ScaleId::Turbo) { " selected" } else { "" }, s.label, s.description)
    }).collect();
    let body = format!(
        "{flash}<h2>Start contributing</h2><section><h3>Contribution scale</h3>{form}\
<label for=\"scale\">Scale</label><select name=\"scale\" id=\"scale\">{options}</select>\
<div class=\"chk\"><input type=\"checkbox\" name=\"cpu\" id=\"cpu\" value=\"1\" checked><label for=\"cpu\">CPU hunter — exact 128-bit counterexample search on a disjoint 50B+ lane</label></div>\
<div class=\"chk\"><input type=\"checkbox\" name=\"gpu\" id=\"gpu\" value=\"1\" checked><label for=\"gpu\">GPU hunter — wgpu compute (Metal 2.3+ / Vulkan / DX12 with 64-bit shader integers; otherwise CPU only), CPU-confirmed</label></div>\
<div class=\"chk\"><input type=\"checkbox\" name=\"free_only\" id=\"free_only\" value=\"1\"><label for=\"free_only\">$0 online mode — free LLM proof drafting only</label></div>\
<p class=\"muted small\">Online drafting sends your proof prompt to the provider. Free routes have rate limits and may be unavailable; this mode never falls back to a paid route. <a href=\"/accounts/add?provider=openrouter&amp;model=openrouter%2Ffree\">Add an OpenRouter free API key</a>.</p>\
<div class=\"chk\"><input type=\"checkbox\" name=\"llm\" id=\"llm\" value=\"1\"><label for=\"llm\">Allow paid LLM prover lanes — connected accounts may incur provider charges</label></div>\
<p class=\"muted small\">Choose either $0 online mode or paid lanes, never both. Paid lanes also send your proof prompt to the provider.</p>\
<p class=\"muted small\">Nothing starts until you press Start. Stopping is always one click on the status page.</p>\
<p><button type=\"submit\">Start</button> <a class=\"btn ghost\" href=\"/status\">Cancel</a></p></form></section>",
        flash = flash(f),
        form = form_open("/start/do")
    );
    html(200, "Start", body, "status", None)
}

fn contribution_config(f: &Fields) -> Result<crate::prover::ContributionConfig, &'static str> {
    if f.flag("llm") && f.flag("free_only") {
        return Err("Choose either $0 online mode or paid lanes, not both.");
    }
    let cfg = crate::prover::ContributionConfig {
        scale: crate::prover::parse_scale_id(&f.trimmed("scale")),
        run_llm: f.flag("llm") || f.flag("free_only"),
        free_only: f.flag("free_only"),
        run_cpu: f.flag("cpu"),
        run_gpu: f.flag("gpu"),
    };
    if !cfg.run_llm && !cfg.run_cpu && !cfg.run_gpu {
        return Err("Enable at least one engine.");
    }
    Ok(cfg)
}

fn start_do(state: &Arc<AppState>, f: &Fields) -> Page {
    let cfg = match contribution_config(f) {
        Ok(cfg) => cfg,
        Err(error) => return redirect(&format!("/start?err={}", enc(error))),
    };
    // Shared actions own contribution state; enter Tokio for synchronous UI requests.
    match crate::with_runtime(|| crate::actions::start_contribution(state, cfg)) {
        Ok(()) => redirect("/status?msg=Contribution+started."),
        Err(error) => redirect(&format!("/start?err={}", enc(&error))),
    }
}

// ───────────────────────────── accounts ─────────────────────────────

fn accounts_page(state: &Arc<AppState>, f: &Fields) -> Page {
    let accounts = state.accounts.snapshot();
    let now = crate::accounts::now_ms();
    let mut body = flash_with(state, f);
    body.push_str("<section><h2>Connected accounts</h2>");
    if accounts.is_empty() {
        body.push_str("<p class=\"muted\">No accounts yet. Add an API key below or use 1-tap OpenRouter sign-in.</p>");
    }
    for a in &accounts {
        let status = if !a.enabled { "<span class=\"muted\">disabled</span>" } else if a.cooldown_until_ms > now { "<span class=\"warn\">cooling down (429)</span>" } else { "<span class=\"ok\">ready</span>" };
        let auth = match a.auth_method { AuthMethod::ApiKey => "API key", AuthMethod::OAuthPkce => "OAuth", AuthMethod::CompanionSession => "Companion session" };
        body.push_str(&format!(
            "<p><b>{}</b> {status}<br><span class=\"small\">{} · {} · {} · drafts {} · verified {} · {} tokens</span><br>\
<a class=\"btn ghost\" href=\"/accounts/toggle?id={}\">{}</a> <a class=\"btn ghost\" href=\"/accounts/add?id={}\">Edit</a> <a class=\"btn danger\" href=\"/accounts/remove?id={}\">Remove</a></p>",
            escape(&a.label),
            escape(&a.provider_name),
            escape(&a.model),
            auth,
            a.drafted_count,
            a.verified_count,
            fmt_u64(a.tokens_used),
            enc(&a.id),
            if a.enabled { "Disable" } else { "Enable" },
            enc(&a.id),
            enc(&a.id)
        ));
    }
    body.push_str("</section><section><h2>Add an account</h2><p><a class=\"btn\" href=\"/accounts/add?provider=openrouter&amp;model=openrouter%2Ffree\">Add $0 OpenRouter account</a></p><p class=\"muted small\">Uses openrouter/free at https://openrouter.ai/api/v1. The provider receives your proof prompt. Enable $0 online mode on Start to restrict drafting to free routes.</p><h3>1-tap sign-in (OAuth PKCE)</h3><p>");
    for p in LEGACY_PRESETS.iter().filter(|p| p.oauth_authorize_url.is_some()) {
        body.push_str(&format!("<a class=\"btn ghost\" href=\"/accounts/oauth?provider={}\"><span class=\"badge\">{}</span>Sign in with {}</a> ", p.id, p.badge, escape(p.name)));
    }
    body.push_str("</p><p class=\"muted small\">The provider's page opens in your system browser; the callback <code>leftafewthingsout://oauth/callback</code> returns here and the token goes straight to the OS keychain. Providers without a configured OAuth client open their key console instead.</p>");
    body.push_str("<h3>API key</h3><p>Every Artificial Analysis leaderboard model is reachable through its API routes:</p>");
    body.push_str("<table><tr><th>Provider</th><th>Wire</th><th>Models</th><th></th></tr>");
    let catalog = crate::catalog::catalog();
    let mut providers: Vec<(String, Value)> = catalog["providers"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    for p in LEGACY_PRESETS {
        if !providers.iter().any(|(k, _)| k == p.id) {
            providers.push((p.id.to_string(), serde_json::json!({"name": p.name, "wire": "openai_compat"})));
        }
    }
    providers.sort_by(|a, b| a.1["name"].as_str().unwrap_or("").cmp(b.1["name"].as_str().unwrap_or("")));
    let models = catalog["models"].as_array().cloned().unwrap_or_default();
    for (pid, p) in &providers {
        let n = models.iter().filter(|m| m["routes"].as_array().is_some_and(|r| r.iter().any(|r| r["providerId"].as_str() == Some(pid.as_str())))).count();
        let models_cell = if n > 0 { format!("{n} models") } else { legacy_preset(pid).map(|l| format!("{} recommended", l.recommended_models.len())).unwrap_or_else(|| "any id".into()) };
        let kind = p["kind"].as_str().unwrap_or("static");
        body.push_str(&format!(
            "<tr><td><b>{}</b> <span class=\"muted small\">{}</span>{}<br><span class=\"small muted\">{}</span></td><td class=\"small\">{}</td><td class=\"small\">{models_cell}</td><td><a class=\"btn ghost\" href=\"/accounts/models?provider={}\">Choose model →</a></td></tr>",
            escape(p["name"].as_str().unwrap_or(pid)),
            escape(pid),
            if kind == "enterprise" { " <span class=\"badge\">needs base URL</span>" } else if kind == "local" { " <span class=\"badge\">local</span>" } else { "" },
            escape(p["note"].as_str().unwrap_or("")),
            wire_str(p["wire"].as_str().unwrap_or("openai_compat")),
            enc(pid)
        ));
    }
    body.push_str("</table><h3>Self-hosted / other OpenAI-compatible host</h3>");
    body.push_str(&format!("{form}<div class=\"row\"><div><label>Provider id (any name)</label><input type=\"text\" name=\"provider\" required placeholder=\"my-vllm\"></div><div><label>Base URL</label><input type=\"url\" name=\"base_url\" required placeholder=\"http://127.0.0.1:8000/v1\"></div></div><p><button type=\"submit\">Continue</button></p></form>", form = form_open("/accounts/models")));
    body.push_str("</section>");
    html(200, "Accounts", body, "accounts", None)
}

fn account_models_page(f: &Fields) -> Page {
    let provider = f.trimmed("provider");
    let base_url = f.trimmed("base_url");
    let catalog = crate::catalog::catalog();
    let cat_provider = catalog["providers"].get(&provider).cloned();
    let legacy = legacy_preset(&provider);
    if cat_provider.is_none() && legacy.is_none() && base_url.is_empty() {
        return redirect("/accounts?err=Unknown+provider.");
    }
    let name = cat_provider.as_ref().and_then(|p| p["name"].as_str()).or_else(|| legacy.map(|l| l.name)).unwrap_or(&provider).to_string();
    let mut body = format!("<h2>Models for {}</h2>{}", escape(&name), flash(f));
    if let Some(key_url) = cat_provider.as_ref().and_then(|p| p["consoleKeyUrl"].as_str()).or_else(|| legacy.map(|l| l.console_key_url)).filter(|u| !u.is_empty()) {
        body.push_str(&format!("<p class=\"small\">Get a key: <a href=\"{}\">{}</a></p>", escape(key_url), escape(key_url)));
    }
    let base_param = if base_url.is_empty() { String::new() } else { format!("&base_url={}", enc(&base_url)) };
    let mut rows: Vec<(Value, String)> = Vec::new();
    for m in crate::catalog::models() {
        let mid = m["routes"]
            .as_array()
            .and_then(|rs| rs.iter().find(|r| r["providerId"].as_str() == Some(provider.as_str()) && r["apiModelId"].is_string()))
            .map(|r| r["apiModelId"].as_str().unwrap_or("").to_string());
        if let Some(mid) = mid {
            rows.push((m, mid));
        }
    }
    if !rows.is_empty() {
        body.push_str("<table><tr><th>Model</th><th>Intelligence Index</th><th class=\"num\">$ / 1M in</th><th class=\"num\">out</th><th class=\"num\">Context</th><th></th></tr>");
        for (m, mid) in &rows {
            body.push_str(&format!(
                "<tr><td><b>{}</b><br><span class=\"small muted\">{} · <code>{}</code></span></td><td>{:.1}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><a class=\"btn ghost\" href=\"/accounts/add?provider={}&model={}&model_name={}{base_param}\">Use</a></td></tr>",
                escape(m["name"].as_str().unwrap_or("")),
                escape(m["creator"].as_str().unwrap_or("")),
                escape(mid),
                m["intelligenceIndex"].as_f64().unwrap_or(0.0),
                fmt_price(m["price1mInputTokens"].as_f64()),
                fmt_price(m["price1mOutputTokens"].as_f64()),
                m["contextWindowTokens"].as_u64().map(fmt_u64).unwrap_or_else(|| "—".into()),
                enc(&provider),
                enc(mid),
                enc(m["name"].as_str().unwrap_or(""))
            ));
        }
        body.push_str("</table>");
    }
    if let Some(l) = legacy {
        body.push_str("<h3>Recommended</h3><p>");
        for m in l.recommended_models {
            body.push_str(&format!("<a class=\"btn ghost\" href=\"/accounts/add?provider={}&model={}\">{}</a> ", l.id, enc(m), escape(m)));
        }
        body.push_str("</p>");
    }
    body.push_str(&format!(
        "<h3>Any model id</h3>{}<input type=\"hidden\" name=\"provider\" value=\"{}\"><input type=\"hidden\" name=\"base_url\" value=\"{}\"><label>Model id</label><input type=\"text\" name=\"model\" required placeholder=\"provider/model-id\"><p><button type=\"submit\">Continue</button></p></form>",
        form_open("/accounts/add"),
        enc(&provider),
        enc(&base_url)
    ));
    html(200, "Models", body, "accounts", None)
}

fn account_add_page(state: &Arc<AppState>, f: &Fields) -> Page {
    let existing = state.accounts.snapshot().into_iter().find(|a| a.id == f.trimmed("id"));
    let (provider, model, base_url, label) = match &existing {
        Some(a) => (a.provider_id.clone(), a.model.clone(), a.base_url.clone().unwrap_or_default(), a.label.clone()),
        None => (f.trimmed("provider"), f.trimmed("model"), f.trimmed("base_url"), f.trimmed("label")),
    };
    let model_name = f.trimmed("model_name");
    let free_route = provider == "openrouter" && model == "openrouter/free";
    let catalog = crate::catalog::catalog();
    let cat_provider = catalog["providers"].get(&provider);
    let name = cat_provider.and_then(|p| p["name"].as_str()).or_else(|| legacy_preset(&provider).map(|l| l.name)).unwrap_or(&provider).to_string();
    let needs_base = cat_provider.is_some_and(|p| p["baseUrl"].as_str().unwrap_or("").is_empty()) && legacy_preset(&provider).is_none();
    let env_var = cat_provider.and_then(|p| p["envVar"].as_str()).unwrap_or("API key");
    let label_default = if !label.is_empty() { label } else { model_name.clone() };
    let body = format!(
        "{flash}<h2>{title}: {name}</h2><section>{form}\
<input type=\"hidden\" name=\"provider\" value=\"{provider}\"><input type=\"hidden\" name=\"id\" value=\"{id}\"><input type=\"hidden\" name=\"model_name\" value=\"{model_name}\">\
<label>Model id <span class=\"muted\">(as the provider's API spells it)</span></label><input type=\"text\" name=\"model\" value=\"{model}\" required>\
{base_field}{free_note}\
<label>API key or token</label><input type=\"password\" name=\"credential\" autocomplete=\"off\" required placeholder=\"{env_var}\">\
<label>Label <span class=\"muted\">(optional)</span></label><input type=\"text\" name=\"label\" value=\"{label_default}\">\
<p class=\"muted small\">Local credential storage uses {backend}. A file fallback lacks OS keychain protection. Your key goes to the provider and is never sent to the hub.</p>\
<p><button type=\"submit\">Save account</button> <a class=\"btn ghost\" href=\"/accounts\">Cancel</a></p></form></section>",
        flash = flash_with(state, f),
        title = if existing.is_some() { "Edit account" } else { "Add account" },
        name = escape(&name),
        form = form_open("/accounts/add/do"),
        provider = enc(&provider),
        id = enc(&existing.as_ref().map(|a| a.id.clone()).unwrap_or_default()),
        model_name = enc(&model_name),
        model = escape(&model),
        base_field = if !free_route && (needs_base || !base_url.is_empty()) { format!("<label>Base URL <span class=\"muted\">(this provider needs one)</span></label><input type=\"url\" name=\"base_url\" value=\"{}\">", escape(&base_url)) } else { String::new() },
        free_note = if free_route { "<p>$0 route: <code>openrouter/free</code> at <code>https://openrouter.ai/api/v1</code> (no URL overrides). <a href=\"https://openrouter.ai/settings/keys\">Get an OpenRouter API key</a>. The provider receives your proof prompt.</p>" } else { "" },
        env_var = escape(env_var),
        label_default = escape(&label_default),
        backend = escape(state.secret_backend.kind)
    );
    html(200, if existing.is_some() { "Edit account" } else { "Add account" }, body, "accounts", None)
}

fn account_add_do(state: &Arc<AppState>, f: &Fields) -> Page {
    let model_name = f.trimmed("model_name");
    let provider = f.trimmed("provider");
    let model = f.trimmed("model");
    let label = f.trimmed("label");
    let id = f.trimmed("id");
    if provider == "openrouter" && model == "openrouter/free" && !f.trimmed("base_url").is_empty() {
        return redirect("/accounts?err=The+free+OpenRouter+route+uses+the+canonical+URL%3B+overrides+are+not+allowed.");
    }
    let res = crate::auth::add_api_key_account(&state.accounts, crate::auth::ApiKeyAccountInput {
        provider: &provider,
        model: &model,
        model_label: (!model_name.is_empty()).then_some(model_name),
        base_url: (!f.trimmed("base_url").is_empty()).then(|| f.trimmed("base_url")),
        credential: f.get("credential").unwrap_or(""),
        label: &label,
        existing_id: (!id.is_empty()).then_some(id.as_str()),
    });
    match res {
        Ok(a) => redirect(&format!("/accounts?msg={}", enc(&format!("Saved account {}.", a.label)))),
        Err(e) => redirect(&format!("/accounts?err={}", enc(&e))),
    }
}

#[allow(deprecated)] // tauri-plugin-shell's `open` is deprecated in favour of tauri-plugin-opener; same behaviour here
fn account_oauth_start<R: tauri::Runtime>(state: &Arc<AppState>, app: &tauri::AppHandle<R>, f: &Fields) -> Page {
    use tauri_plugin_shell::ShellExt;
    let provider = f.trimmed("provider");
    let client_id = f.trimmed("client_id");
    let session = match crate::pkce::build_session(&provider, (!client_id.is_empty()).then_some(client_id.as_str()), None, None) {
        Ok(s) => s,
        Err(e) => return redirect(&format!("/accounts?err={}", enc(&e))),
    };
    let preset = legacy_preset(&provider);
    let model = preset.map(|p| p.default_model.to_string()).unwrap_or_default();
    state.accounts.set_pending_oauth(crate::accounts::PendingOAuth {
        session: session.clone(),
        client_id: (!client_id.is_empty()).then_some(client_id),
        model_label: None,
        base_url: None,
        model,
        label: preset.map(|p| p.name.to_string()).unwrap_or_else(|| provider.clone()),
    });
    let _ = app.shell().open(&session.authorize_url, None);
    if preset.is_some_and(|p| session.authorize_url == p.console_key_url) {
        return redirect("/accounts?msg=Key+console+opened+in+your+browser;+paste+the+key+under+API+key.");
    }
    let body = format!(
        "<h2>Finish sign-in in your browser</h2><p>Your browser opened <code>{}</code>. After you approve access it returns to this app automatically and the token is stored in the OS keychain.</p><p>If nothing happens, paste the URL you were redirected to (<code>leftafewthingsout://oauth/callback?code=…</code>):</p>\
{form}<label>Callback URL</label><textarea name=\"callback\" required></textarea><p><button type=\"submit\">Complete sign-in</button> <a class=\"btn ghost\" href=\"/accounts\">Back to accounts</a></p></form>",
        escape(&session.authorize_url),
        form = form_open("/accounts/oauth/paste")
    );
    html(200, "Sign in", body, "accounts", None)
}

/// Exchange the callback's code for a credential and store it as an account. Called from the
/// paste form and from the `leftafewthingsout://oauth/callback` deep-link handler.
pub fn complete_oauth(accounts: &crate::accounts::AccountStore, callback_url: String) -> Result<String, String> {
    crate::auth::complete_oauth(accounts, callback_url, |session, code, client_id| {
        blocking(async move { crate::pkce::exchange_code(&session, &code, client_id.as_deref()).await })
            .ok_or_else(|| "token exchange timed out".to_string())?
    })
}

// ───────────────────────────── models ─────────────────────────────

fn models_page(f: &Fields) -> Page {
    let creator = f.trimmed("creator");
    let q = f.trimmed("q").to_lowercase();
    let models = crate::catalog::models();
    let creators = crate::catalog::creators();
    let mut body = format!("<h2>Artificial Analysis LLM leaderboard</h2>{}", flash(f));
    body.push_str(&format!("<p class=\"muted\">{} of {} models from {} creators are callable through {} API routes (OpenRouter, Hugging Face Inference Router for every open-weight model, first-party APIs). Intelligence Index as scored by artificialanalysis.ai; a route badge adds that model as an account. The remaining models are closed-weight releases whose first-party API ids are not published — add them under Accounts with any provider.</p>", crate::catalog::routable_models().len(), models.len(), creators.len(), crate::catalog::route_count()));
    body.push_str(&format!(
        "{}<div class=\"row\"><div><label>Creator</label><select name=\"creator\"><option value=\"\">All creators</option>{}</select></div><div><label>Search</label><input type=\"text\" name=\"q\" value=\"{}\"></div><div><button type=\"submit\">Filter</button></div></div></form>",
        form_open("/models"),
        creators.iter().map(|c| format!("<option value=\"{}\"{}>{}</option>", enc(c), if c == &creator { " selected" } else { "" }, escape(c))).collect::<String>(),
        escape(&q)
    ));
    let mut shown = 0;
    body.push_str("<table><tr><th>Model</th><th>Intelligence Index</th><th class=\"num\">$ / 1M in</th><th class=\"num\">out</th><th class=\"num\">Context</th><th>Open weights</th><th>API routes</th></tr>");
    for m in &models {
        if !creator.is_empty() && m["creator"].as_str() != Some(creator.as_str()) {
            continue;
        }
        if !q.is_empty() && !m["name"].as_str().unwrap_or("").to_lowercase().contains(&q) && !m["creator"].as_str().unwrap_or("").to_lowercase().contains(&q) {
            continue;
        }
        shown += 1;
        if shown > 120 {
            continue;
        }
        let routes: Vec<Value> = m["routes"].as_array().map(|rs| rs.iter().filter(|r| r["apiModelId"].is_string()).cloned().collect()).unwrap_or_default();
        let route_links: Vec<String> = routes.iter().take(6).map(|r| {
            let pid = r["providerId"].as_str().unwrap_or("");
            let badge = crate::catalog::provider(pid).and_then(|p| p["badge"].as_str().map(str::to_string)).unwrap_or_else(|| pid.to_string());
            format!("<a class=\"badge\" href=\"/accounts/add?provider={}&model={}&model_name={}\" title=\"{} via {}\">{}</a>", enc(pid), enc(r["apiModelId"].as_str().unwrap_or("")), enc(m["name"].as_str().unwrap_or("")), escape(r["apiModelId"].as_str().unwrap_or("")), escape(pid), escape(&badge))
        }).collect();
        body.push_str(&format!(
            "<tr><td><b>{}</b><br><span class=\"small muted\">{}</span></td><td>{:.1}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td><td>{}</td></tr>",
            escape(m["name"].as_str().unwrap_or("")),
            escape(m["creator"].as_str().unwrap_or("")),
            m["intelligenceIndex"].as_f64().unwrap_or(0.0),
            fmt_price(m["price1mInputTokens"].as_f64()),
            fmt_price(m["price1mOutputTokens"].as_f64()),
            m["contextWindowTokens"].as_u64().map(fmt_u64).unwrap_or_else(|| "—".into()),
            yes_no(m["isOpenWeights"].as_bool().unwrap_or(false)),
            route_links.join("")
        ));
    }
    body.push_str("</table>");
    if shown > 120 {
        body.push_str(&format!("<p class=\"muted\">Showing 120 of {shown}; filter by creator or search to narrow.</p>"));
    }
    html(200, "Models", body, "models", None)
}

// ───────────────────────────── Iroh ─────────────────────────────

fn iroh_summary(mesh: &crate::mesh::MeshStatus) -> String {
    format!(
        "<div class=\"grid\">{connected}{online}{node}{relay}{mode}{lat}</div>",
        connected = kpi(if mesh.connected { "up" } else { "down" }, "loopback tunnel"),
        online = kpi(yes_no(mesh.online), "hub answered /health"),
        node = kpi(escape(mesh.node_id.as_deref().unwrap_or("not bound")), "node id"),
        relay = kpi(escape(mesh.relay_urls.first().map(String::as_str).unwrap_or("—")), "relay"),
        mode = kpi(escape(mesh.mode.as_deref().unwrap_or("—")), "wire mode"),
        lat = kpi(mesh.last_latency_ms.map(|l| format!("{l} ms")).unwrap_or_else(|| "—".into()), "last round trip")
    )
}

fn iroh_page(state: &Arc<AppState>, f: &Fields) -> Page {
    let mesh = state.mesh.status();
    let mut body = flash_with(state, f);
    body.push_str(&public_join_card(state));
    body.push_str("<section><h2>Iroh QUIC mesh</h2>");
    body.push_str(&iroh_summary(&mesh));
    if let Some(t) = &mesh.ticket_redacted {
        body.push_str(&format!("<p class=\"small\">Connected ticket <code>{}</code>{}", escape(t), mesh.tunnel_local.as_deref().map(|l| format!(" via loopback <code>{}</code>", escape(l))).unwrap_or_default()));
    }
    if let Some(e) = &mesh.last_error {
        body.push_str(&format!("<p class=\"bad small\">{}</p>", escape(e)));
    }
    body.push_str("</section>");
    body.push_str(&format!(
        "<section><h2>Connect to a hub ticket</h2>\
<p class=\"muted small\">Paste the hub's <code>endpoint…</code> ticket (iroh 1.x) or a <code>leftafewthingsout://connect?…</code> invite; legacy <code>node…</code> tickets are rejected with a hint. The app opens an end-to-end encrypted QUIC tunnel and a loopback HTTP endpoint at <code>{}</code> that every hub client then uses.</p>\
{form}<label>Hub ticket or invite</label><textarea name=\"ticket\" required placeholder=\"endpoint…  or  leftafewthingsout://connect?ticket=…\"></textarea>\
<div class=\"row\"><div><label>Wire mode</label><select name=\"mode\"><option value=\"auto\">auto (native ALPN, then dumbpipe)</option><option value=\"lafto\">/lafto/hub/1</option><option value=\"dumbpipe\">dumbpipe v0.40 (DUMBPIPEV0)</option></select></div><div><button type=\"submit\">Connect</button> <button type=\"submit\" name=\"probe\" value=\"1\">Probe only</button></div></div></form>\
<p><a class=\"btn ghost\" href=\"/iroh/disconnect\">Close tunnel</a></p></section>",
        crate::state::TUNNEL_BASE,
        form = form_open("/iroh/connect")
    ));
    body.push_str(&format!(
        "<section><h2>Host a gateway on this device</h2>\
<p class=\"muted small\">Accept Iroh connections for a hub HTTP server running here and forward them over the mesh — i.e. make this machine reachable by ticket.</p>\
{form}<div class=\"row\"><div><label>Local hub target</label><input type=\"text\" name=\"target\" value=\"{}\"></div><div><button type=\"submit\">Start gateway</button></div></div></form>\
{gateway}</section>",
        escape(mesh.gateway_target.as_deref().unwrap_or(iroh_mesh::tunnel::DEFAULT_HUB_TARGET)),
        form = form_open("/iroh/gateway"),
        gateway = mesh.gateway_ticket.as_deref().map(|t| format!("<p>This device's ticket (share it):</p><pre>{}</pre>", escape(t))).unwrap_or_default()
    ));
    html(200, "Iroh", body, "iroh", if mesh.connected && !mesh.online { Some(5) } else { None })
}

fn public_join_card(state: &Arc<AppState>) -> String {
    if crate::network::public_join_status(state) == crate::network::PublicJoinStatus::Connecting {
        return "<section><h2>Joining the public network…</h2><p><a href=\"/iroh/join-status\">View connection progress</a></p></section>".into();
    }
    if state.hub_url().is_some() || state.hub_config().iroh_ticket.is_some() {
        return String::new();
    }
    format!("<section><h2>Join the public network</h2><p>Connect through the app's trusted public Iroh gateway. Choose accounts and computing options after joining.</p>{}<input type=\"hidden\" name=\"join\" value=\"1\"><button type=\"submit\">Join public network</button></form><p class=\"small muted\">Have another hub? Manual ticket and invite connections remain available on the Iroh page.</p></section>", form_open("/iroh/join-public"))
}

fn public_join(state: &Arc<AppState>, f: &Fields) -> Page {
    if !f.flag("join") {
        return redirect("/iroh/join-status");
    }
    match crate::network::begin_public_join(state) {
        Ok(attempt) => {
            let state = state.clone();
            tauri::async_runtime::spawn(async move {
                let _ = crate::network::join_public(&state, attempt).await;
            });
            redirect("/iroh/join-status")
        }
        Err(error) => redirect(&format!("/iroh/join-status?err={}", enc(&error))),
    }
}

fn public_join_page(state: &Arc<AppState>, f: &Fields) -> Page {
    use crate::network::PublicJoinStatus;
    let status = crate::network::public_join_status(state);
    let pending = status == PublicJoinStatus::Connecting;
    let mut body = flash_with(state, f);
    match status {
        PublicJoinStatus::Connecting => body.push_str("<section><h2>Joining the public network…</h2><p>Checking the gateway identity and connecting over Iroh. This page updates automatically.</p></section>"),
        PublicJoinStatus::Joined if state.mesh.status().online && state.mesh.status().connected => body.push_str("<section><h2>Joined the public network</h2><p><a class=\"btn\" href=\"/hub\">View hub and register</a> <a class=\"btn ghost\" href=\"/start\">Choose how to contribute</a></p></section>"),
        PublicJoinStatus::Joined => body.push_str("<section><h2>Public connection is offline</h2><p>Your public hub settings are saved. Open the Iroh page to inspect or reconnect the tunnel.</p></section>"),
        PublicJoinStatus::Failed(error) => {
            body.push_str(&format!("<section><h2>Could not join</h2><p class=\"bad\">{}</p></section>", escape(&error)));
            body.push_str(&public_join_card(state));
        }
        PublicJoinStatus::Idle => body.push_str(&public_join_card(state)),
    }
    body.push_str("<p><a href=\"/iroh\">Manual connection settings</a></p>");
    html(200, "Public network", body, "iroh", pending.then_some(2))
}

fn iroh_connect(state: &Arc<AppState>, f: &Fields) -> Page {
    let invite = f.trimmed("ticket");
    let mode = match f.trimmed("mode").as_str() {
        "lafto" => "lafto",
        "dumbpipe" => "dumbpipe",
        _ => "auto",
    }
    .to_string();
    let probe_only = f.flag("probe");
    // Refuse a malformed or secret-shaped invite right here: no task, no "Connecting…" page, no
    // connection attempt. (The shared network operation parses it again when it runs.)
    if let Err(e) = crate::swarm::parse_invite(&invite) {
        return redirect(&format!("/iroh?err={}", enc(&e)));
    }
    // Keep the shared network operation off the protocol handler.
    let st = state.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::network::connect(&st, &invite, &mode, probe_only).await {
            st.set_notice(false, e);
        }
    });
    let msg = if probe_only { "Probing the hub over Iroh…" } else { "Connecting over Iroh (end-to-end encrypted QUIC)…" };
    html(200, "Iroh", format!("<h2>{msg}</h2><p class=\"muted\">This page refreshes itself when the result is in.</p>"), "iroh", Some(3))
}

fn iroh_gateway(state: &Arc<AppState>, f: &Fields) -> Page {
    let target = f.trimmed("target");
    let target = if target.is_empty() { None } else { Some(target) };
    let st = state.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::network::start_gateway(&st, target).await {
            st.set_notice(false, e);
        }
    });
    html(200, "Iroh", "<h2>Starting the gateway…</h2><p class=\"muted\">Binding your Iroh identity and waiting for the relay; this page refreshes itself.</p>".into(), "iroh", Some(4))
}

// ───────────────────────────── hub ─────────────────────────────

fn hub_page(state: &Arc<AppState>, f: &Fields) -> Page {
    let hub = state.hub_config();
    let snap = state.hub_snapshot();
    let registered = state.public_credentials().is_some();
    let mut body = flash_with(state, f);
    body.push_str("<section><h2>Hub connection</h2>");
    body.push_str(&format!(
        "{}<div class=\"row\"><div><label>Hub URL</label><input type=\"url\" name=\"hub_url\" value=\"{}\" placeholder=\"{} or https://hub.example\"></div><div><label>Handle (Left to Solve)</label><input type=\"text\" name=\"handle\" value=\"{}\" pattern=\"[a-zA-Z0-9][a-zA-Z0-9._-]{{1,47}}\"></div><div><label>Payout address <span class=\"muted\">(optional)</span></label><input type=\"text\" name=\"payout_address\" value=\"{}\"></div></div><p><button type=\"submit\">Save</button> <a class=\"btn ghost\" href=\"/hub/refresh\">Refresh data</a> <a class=\"btn ghost\" href=\"/iroh\">Connect over Iroh</a></p></form>",
        form_open("/hub/save"),
        escape(hub.hub_url.as_deref().unwrap_or("")),
        crate::state::TUNNEL_BASE,
        escape(&hub.handle),
        escape(hub.payout_address.as_deref().unwrap_or(""))
    ));
    body.push_str(&format!("<p class=\"small\">Peer id <code>{}</code>{}{}</p>", escape(&hub.peer_id), hub.node_id.as_deref().map(|n| format!(" · public node <code>{}</code>", escape(n))).unwrap_or_default(), if registered { " · <span class=\"ok\">registered</span>" } else { "" }));
    if registered {
        body.push_str("<p><a class=\"btn danger\" href=\"/hub/unregister\">Forget node credentials</a></p>");
    }
    body.push_str("</section>");
    if !registered {
        body.push_str(&format!(
            "<section><h2>Register as a public node</h2>{}<input type=\"hidden\" name=\"handle\" value=\"{}\"><p class=\"muted small\">Registers your handle with the hub (bring-your-own LLM, Lean 4 proofs, CPU/GPU counterexamples). The hub returns a <code>node_token</code> that is stored in the OS keychain; only that token ever leaves the device.</p><p><button type=\"submit\">Register</button></p></form></section>",
            form_open("/hub/register"),
            escape(&hub.handle)
        ));
    }
    body.push_str("<section><h2>Protocol economics</h2>");
    match &snap.economics {
        Some(e) => {
            body.push_str(&format!("<p><b>{}</b></p><p class=\"small muted\">epoch {} · {} · ledger length {} · head <code>{}</code></p>", escape(&e.describe()), escape(&e.epoch), escape(&e.settlement_model), fmt_u64(snap.ledger_length), escape(&snap.ledger_head)));
        }
        None => body.push_str(&format!("<p class=\"muted\">No hub data yet. This app's schedule: {}.</p>", escape(&crate::fees::schedule_desc()))),
    }
    if let Some(c) = &snap.coordinator {
        body.push_str(&format!("<p>Coordinator fee account <b>{}</b>: {} verified proofs, <b>{}</b> liquid points accrued as protocol fee.</p>", escape(c["handle"].as_str().unwrap_or(crate::fees::FEE_RECIPIENT_HANDLE)), c["verified_proofs"].as_u64().unwrap_or(0), fmt_pts(c["protocol_fee_points"].as_f64().unwrap_or(0.0))));
    }
    if let Some(e) = &snap.last_error {
        body.push_str(&format!("<p class=\"bad small\">{}</p>", escape(e)));
    }
    body.push_str("</section><section><h2>Leaderboard</h2>");
    if snap.rows.is_empty() {
        body.push_str("<p class=\"muted\">No verified proofs yet.</p>");
    } else {
        body.push_str("<table><tr><th>#</th><th>Handle</th><th class=\"num\">Proofs</th><th class=\"num\">Gross</th><th class=\"num\">Fee</th><th class=\"num\">Net credit</th></tr>");
        for (i, r) in snap.rows.iter().enumerate() {
            let fee_pct = if r.gross_liquid_points > 0.0 { format!(" ({:.1}%)", 100.0 * r.protocol_fee_points / r.gross_liquid_points) } else { String::new() };
            body.push_str(&format!("<tr><td>{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}{fee_pct}</td><td class=\"num\">{}</td></tr>", i + 1, escape(&r.handle), r.verified_proofs, fmt_pts(r.gross_liquid_points), fmt_pts(r.protocol_fee_points), fmt_pts(r.net_contributor_credit)));
        }
        body.push_str("</table>");
    }
    if let Some(h) = &snap.health {
        let s = crate::swarm::summarize_health(h);
        body.push_str(&format!("<p class=\"small muted\">Hub {} · {} peers online · {} leases issued · {} hits</p>", escape(&s.status_label), s.nodes_online, s.leases_issued, s.hits_count));
    }
    body.push_str("</section>");
    html(200, "Hub", body, "hub", if state.hub_url().is_some() { Some(15) } else { None })
}

fn hub_save(state: &Arc<AppState>, f: &Fields) -> Page {
    match crate::network::save_hub(
        state,
        &f.trimmed("hub_url"),
        &f.trimmed("handle"),
        &f.trimmed("payout_address"),
    ) {
        Ok(()) => redirect("/hub?msg=Saved."),
        Err(e) => redirect(&format!("/hub?err={}", enc(&e))),
    }
}

fn hub_register(state: &Arc<AppState>, f: &Fields) -> Page {
    let handle = f.trimmed("handle");
    let payout = f.trimmed("payout_address");
    // Network + keychain write happen off the protocol handler; the Hub page shows the outcome.
    let st = state.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::network::register(&st, &handle, &payout).await {
            st.set_notice(false, e);
        }
    });
    html(200, "Hub", "<h2>Registering as a public node…</h2><p class=\"muted\">The hub returns a node token that goes straight to the OS keychain. This page refreshes itself.</p>".into(), "hub", Some(3))
}

// ───────────────────────────── logs / fees ─────────────────────────────

fn logs_page(state: &Arc<AppState>, f: &Fields) -> Page {
    let lines = state.contribution().map(|c| c.log.snapshot()).unwrap_or_default();
    let text = if lines.is_empty() { "No activity yet. Start contributing on the status page.".to_string() } else { lines.iter().map(|(t, l)| format!("{} {l}", fmt_time(*t))).collect::<Vec<_>>().join("\n") };
    let body = format!("{}<h2>Activity log</h2><div class=\"log\">{}</div><p><a class=\"btn ghost\" href=\"/status\">Back</a></p>", flash(f), escape(&text));
    html(200, "Logs", body, "logs", Some(3))
}

fn fees_page() -> Page {
    let rows = [1.0, 10.0, 28.0, 46.0, 100.0, 123.4567, 1000.0]
        .iter()
        .map(|g| {
            let s = crate::fees::split(*g, crate::fees::FEE_BPS);
            format!("<tr><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>", fmt_pts(s.gross_points), fmt_pts(s.fee_points), fmt_pts(s.net_contributor_credit))
        })
        .collect::<String>();
    // The headline states the percentage first and the basis points second: `10.00% (1000 bps)`.
    let pct = crate::fees::FEE_BPS as f64 / 100.0;
    let body = format!(
        "<h2>Protocol fee</h2><section><p>Every verified proof's liquid points are split at settlement: <b>{pct:.2}% ({} bps) goes to the coordinator account <code>{}</code> ({})</b>; the contributor is credited the remaining <b>{:.0}%</b>. The hub applies the same formula (rounded half-even to 4 decimals) and records <code>protocol_fee_points</code>, <code>net_contributor_credit</code> and <code>fee_recipient</code> in every settled submission and its SHA-256 hash-chained ledger entry.</p><table><tr><th class=\"num\">Gross points</th><th class=\"num\">Fee → faddat</th><th class=\"num\">Contributor credit</th></tr>{rows}</table><p class=\"small muted\">A hub started with <code>--fee-bps 0</code> is an explicit fee waiver; the default is 1000 bps.</p></section>",
        crate::fees::FEE_BPS,
        crate::fees::FEE_RECIPIENT_HANDLE,
        crate::fees::FEE_RECIPIENT_ACCOUNT,
        100.0 - pct
    );
    html(200, "Fees", body, "fees", None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_and_encodes_urls() {
        assert_eq!(escape("<b a=\"x\">&'"), "&lt;b a=&quot;x&quot;&gt;&amp;&#39;");
        assert_eq!(enc("a b/c"), "a%20b%2Fc");
        assert_eq!(enc("model-1.0~x"), "model-1.0~x");
    }

    #[test]
    fn field_parsing_reads_query_and_form_bodies() {
        let fields: Vec<(String, String)> = url::form_urlencoded::parse(b"scale=turbo&cpu=1&llm=").into_owned().collect();
        let f = Fields(fields);
        assert_eq!(f.trimmed("scale"), "turbo");
        assert!(f.flag("cpu"));
        assert!(!f.flag("llm"));
        assert!(!f.flag("gpu"));
        let mp = parse_multipart("multipart/form-data; boundary=X", b"--X\r\nContent-Disposition: form-data; name=\"ticket\"\r\n\r\nendpointabc\r\n--X--\r\n");
        assert_eq!(mp, vec![("ticket".to_string(), "endpointabc".to_string())]);
    }

    #[test]
    fn number_formatting() {
        assert_eq!(fmt_u64(0), "0");
        assert_eq!(fmt_u64(1234), "1,234");
        assert_eq!(fmt_u64(50_000_000_000), "50,000,000,000");
        assert_eq!(fmt_price(Some(0.005)), "0.005");
        assert_eq!(fmt_price(Some(4.0)), "4.00");
        assert_eq!(fmt_price(None), "—");
        assert_eq!(fmt_pts(46.0), "46");
        assert_eq!(fmt_pts(12.3457), "12.3457");
        assert_eq!(fmt_pts(16.945), "16.945");
        assert_eq!(fmt_pts(4.6), "4.6");
    }

    #[test]
    fn footer_states_the_ten_percent_cut() {
        let page = layout("Test", "<p>x</p>", "fees", None);
        assert!(page.contains("10% of every verified proof's liquid points"));
        assert!(page.contains("<code>faddat</code> (@faddat); you keep 90%"));
        assert!(page.contains("never sent to the LeftAFewThingsOut hub"));
        assert!(!page.contains("<script"));
    }

    #[test]
    fn fees_page_lists_split_vectors() {
        let page = fees_page();
        assert!(page.html.contains("<td class=\"num\">46</td><td class=\"num\">4.6</td><td class=\"num\">41.4</td>"));
        assert!(page.html.contains("@faddat"));
        // The headline is a percentage, not the raw basis-point count.
        assert!(page.html.contains("<b>10.00% (1000 bps) goes to the coordinator account <code>@faddat</code> (faddat)</b>; the contributor is credited the remaining <b>90%</b>"), "{}", page.html);
        assert!(!page.html.contains("1000 (1000 bps)"));
    }

    #[test]
    fn models_page_reports_coverage_and_lists_hf_routes() {
        let page = models_page(&Fields(vec![]));
        let callable = crate::catalog::routable_models().len();
        let total = crate::catalog::model_count();
        assert!(page.html.contains(&format!("{} of {total} models", callable)), "{callable}/{total}");
        assert!(page.html.contains("aa-model-weights") || page.html.contains("huggingface"), "HF routes shown");
        assert!(page.html.contains("Intelligence Index"));
        let filtered = models_page(&Fields(vec![("creator".into(), "Alibaba".into())]));
        assert!(filtered.html.contains("<option value=\"Alibaba\" selected>"));
    }
}

/// Drives the real `lts://` protocol handler on Tauri's mock runtime: no window, no keychain.
#[cfg(test)]
mod handler_tests {
    use super::*;
    use tauri::http::Request;
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

    fn app() -> tauri::App<MockRuntime> {
        // `generate_context!` may only run once per crate (lib.rs owns it); the mock runtime
        // needs no assets because every page is rendered in Rust.
        let app = mock_builder().build(mock_context(noop_assets())).expect("mock app");
        let dir = tempfile::tempdir().unwrap().keep();
        let state = AppState::new_for_test(dir).expect("test state");
        app.manage(Arc::new(state));
        app
    }

    fn get(app: &tauri::App<MockRuntime>, path: &str) -> (u16, String) {
        let req = Request::builder().uri(format!("{}{}", SCHEME_BASE, path)).body(Vec::new()).unwrap();
        let resp = respond(app.handle(), req);
        let status = resp.status().as_u16();
        let headers: Vec<String> = resp.headers().keys().map(|k| k.to_string()).collect();
        assert!(headers.iter().any(|h| h == "content-security-policy"), "pages must carry a CSP");
        (status, String::from_utf8(resp.body().to_vec()).unwrap())
    }

    fn post(app: &tauri::App<MockRuntime>, path: &str, body: &str) -> (u16, String) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("{}{}", SCHEME_BASE, path))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body.as_bytes().to_vec())
            .unwrap();
        let resp = respond(app.handle(), req);
        (resp.status().as_u16(), String::from_utf8(resp.body().to_vec()).unwrap())
    }

    #[test]
    fn status_page_renders_with_fee_footer_and_catalog_size() {
        let app = app();
        let (status, html) = get(&app, "/status");
        assert_eq!(status, 200);
        assert!(html.contains("Protocol fee: 10% of every verified proof's liquid points"));
        assert!(html.contains("<code>faddat</code> (@faddat); you keep 90%"));
        assert!(html.contains(&format!("{} Artificial Analysis models", crate::catalog::model_count())));
        assert!(html.contains("Not contributing"));
        assert!(html.contains("href=\"/start\">Start contributing"));
        assert!(!html.contains("<script"));
        let (_, root) = get(&app, "/");
        assert_eq!(root, html);
        let (status, _) = get(&app, "/nope");
        assert_eq!(status, 404);
    }

    #[test]
    fn public_join_is_explicit_and_progress_page_never_starts_work() {
        let app = app();
        let state = app.state::<Arc<AppState>>();
        let (_, page) = get(&app, "/status");
        assert!(page.contains("action=\"/iroh/join-public\""));
        assert!(page.contains("Join public network"));
        assert!(!page.contains(crate::network::PUBLIC_TICKET_URL));
        for _ in 0..2 {
            let (_, progress) = get(&app, "/iroh/join-status");
            assert!(!progress.contains("http-equiv=\"refresh\""));
            assert_eq!(crate::network::public_join_status(&state), crate::network::PublicJoinStatus::Idle);
            assert!(state.hub_url().is_none());
            assert!(state.contribution().is_none());
        }
        let (_, redirect) = post(&app, "/iroh/join-public", "");
        assert!(redirect.contains("url=/iroh/join-status"));
        assert_eq!(crate::network::public_join_status(&state), crate::network::PublicJoinStatus::Idle);
        #[cfg(not(target_os = "android"))]
        {
            let (_, redirect) = get(&app, "/iroh/join-public?join=1");
            assert!(redirect.contains("url=/iroh/join-status"));
            assert_eq!(crate::network::public_join_status(&state), crate::network::PublicJoinStatus::Idle);
        }
        let attempt = crate::network::begin_public_join(&state).unwrap();
        let (_, progress) = get(&app, "/iroh/join-status");
        assert!(progress.contains("http-equiv=\"refresh\" content=\"2\""));
        assert!(!progress.contains("action=\"/iroh/join-public\""));
        drop(attempt);
        let (_, failed) = get(&app, "/iroh/join-status");
        assert!(failed.contains("Could not join"));
        assert!(failed.contains("action=\"/iroh/join-public\""));
        let mut configured = state.hub_config();
        configured.hub_url = Some("http://127.0.0.1:7420".into());
        state.set_hub_config(configured).unwrap();
        let (_, page) = get(&app, "/status");
        assert!(!page.contains("action=\"/iroh/join-public\""));
    }

    #[test]
    fn hub_page_handles_hubs_with_and_without_a_coordinator_block() {
        let app = app();
        let state = app.state::<Arc<AppState>>();
        // Shape published by a hub still running an older build: fee waived, no coordinator totals.
        let old = serde_json::json!({"coordinator_handle":"@faddat","current_fee_bps":0,"epoch":"genesis-v1","fee_denomination":"liquid_points_credit","planned_steady_fee_bps":500,"settlement_model":"sha256-hash-chained-proof-of-useful-math"});
        state.hub.set_snapshot(crate::state::HubSnapshot { economics: Some(crate::swarm::parse_economics(&old)), ..Default::default() });
        let (status, html) = get(&app, "/hub");
        assert_eq!(status, 200);
        assert!(html.contains("0.00% now (waiver), 5.00% at steady state → @faddat"));
        assert!(!html.contains("Coordinator fee account"), "no zeroed fee line for a hub that publishes none");

        // Current hub: the coordinator's accrued fee and 4-decimal amounts are shown as settled.
        let economics = serde_json::json!({"current_fee_bps":1000,"planned_steady_fee_bps":1000,"fee_recipient":{"handle":"@faddat","account":"faddat"}});
        state.hub.set_snapshot(crate::state::HubSnapshot {
            economics: Some(crate::swarm::parse_economics(&economics)),
            coordinator: Some(serde_json::json!({"handle":"@faddat","account":"faddat","verified_proofs":2,"protocol_fee_points":16.945})),
            rows: vec![crate::swarm::LeaderboardEntry {
                handle: "e2e_contributor".into(),
                payout_address: String::new(),
                verified_proofs: 2,
                gross_liquid_points: 169.45,
                protocol_fee_points: 16.945,
                net_contributor_credit: 152.505,
                last_receipt_seq: None,
            }],
            ..Default::default()
        });
        let (status, html) = get(&app, "/hub");
        assert_eq!(status, 200);
        assert!(html.contains("10.00% of every verified proof&#39;s points → @faddat (faddat)"));
        assert!(html.contains("Coordinator fee account <b>@faddat</b>: 2 verified proofs, <b>16.945</b> liquid points accrued as protocol fee."));
        assert!(html.contains("<td class=\"num\">169.45</td><td class=\"num\">16.945 (10.0%)</td><td class=\"num\">152.505</td>"));
    }

    #[test]
    fn models_and_fees_pages_render() {
        let app = app();
        let (status, html) = get(&app, "/models");
        assert_eq!(status, 200);
        assert!(html.contains("Artificial Analysis LLM leaderboard"));
        assert!(html.contains("Intelligence Index"));
        assert!(html.contains("/accounts/add?provider=huggingface&amp;model=") || html.contains("/accounts/add?provider=huggingface&model="));
        let (status, html) = get(&app, "/fees");
        assert_eq!(status, 200);
        assert!(html.contains("<td class=\"num\">46</td><td class=\"num\">4.6</td><td class=\"num\">41.4</td>"));
    }

    #[test]
    fn adding_an_account_by_form_stores_the_key_in_the_secret_store_only() {
        let app = app();
        let (_, html) = get(&app, "/accounts/models?provider=huggingface");
        assert!(html.contains("router.huggingface.co") || html.contains("Choose") || html.contains("Any model id"));
        let (status, _) = post(&app, "/accounts/add/do", "provider=huggingface&model=openai%2Fgpt-oss-120b&model_name=GPT-OSS+120B&credential=hf_testToken1234567890&label=My+HF");
        assert_eq!(status, 200);
        let state = app.state::<Arc<AppState>>();
        let accounts = state.accounts.snapshot();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].provider_id, "huggingface");
        assert_eq!(accounts[0].model, "openai/gpt-oss-120b");
        assert_eq!(state.accounts.credential(&accounts[0].id).unwrap(), "hf_testToken1234567890");
        let (_, html) = get(&app, "/accounts");
        assert!(html.contains("My HF") && html.contains("openai/gpt-oss-120b"));
        assert!(!html.contains("hf_testToken"), "credential must never be rendered");
        // bad model id for a catalog provider is refused
        let (_, _) = post(&app, "/accounts/add/do", "provider=anthropic&model=not-a-model&credential=sk-ant-test-test-test");
        assert_eq!(state.accounts.snapshot().len(), 1);
    }

    #[test]
    fn hub_and_iroh_pages_render_and_reject_bad_invites() {
        let app = app();
        let (status, html) = get(&app, "/hub");
        assert_eq!(status, 200);
        assert!(html.contains("Protocol economics"));
        assert!(html.contains("10% (1000 bps)"));
        let (_, html) = get(&app, "/iroh");
        assert!(html.contains("Iroh QUIC mesh") && html.contains("Host a gateway"));
        // a malformed ticket is bounced back to the Iroh page with an error, no connection attempted
        let (_, html) = post(&app, "/iroh/connect", "ticket=node&mode=auto");
        assert!(html.contains("url=/iroh?err="), "{html}");
        let (_, html) = post(&app, "/iroh/connect", "ticket=sk-abcdefghijklmnopqrstuvwxyz123456&mode=auto");
        assert!(html.contains("err="));
        // hub settings persist without secrets
        let (_, _) = post(&app, "/hub/save", "hub_url=http%3A%2F%2F127.0.0.1%3A7420&handle=mobile_tester&payout_address=ed25519%3Awallet");
        let state = app.state::<Arc<AppState>>();
        let hub = state.hub_config();
        assert_eq!(hub.hub_url.as_deref(), Some("http://127.0.0.1:7420"));
        assert_eq!(hub.handle, "mobile_tester");
        assert!(state.hub_url().is_some());
    }

    #[test]
    fn stop_and_start_routes() {
        let app = app();
        let (_, html) = get(&app, "/start");
        assert!(html.contains("action=\"/start/do\"") && html.contains("name=\"scale\""));
        // starting with nothing enabled bounces back
        let (_, html) = post(&app, "/start/do", "scale=eco");
        assert!(html.contains("url=/start?err="));
        let (_, html) = post(&app, "/start/do", "scale=eco&cpu=1");
        assert!(html.contains("url=/status?msg=Contribution+started."));
        let state = app.state::<Arc<AppState>>();
        assert!(state.contribution().is_some_and(|c| c.stats().running));
        let (_, html) = get(&app, "/stop");
        assert!(html.contains("url=/status?msg=Contribution+stopped."));
        assert!(state.contribution().is_none());
        assert!(state.hunter.lock().unwrap().is_none());
    }

    #[test]
    fn free_online_and_paid_modes_require_separate_explicit_consent() {
        let app = app();
        let (_, html) = get(&app, "/start");
        assert!(html.contains("$0 online mode"));
        assert!(html.contains("sends your proof prompt to the provider"));
        assert!(html.contains("name=\"free_only\" id=\"free_only\" value=\"1\">"));
        assert!(html.contains("name=\"llm\" id=\"llm\" value=\"1\">"));
        let free = contribution_config(&Fields(vec![("free_only".into(), "1".into())])).unwrap();
        assert!(free.run_llm && free.free_only);
        let paid = contribution_config(&Fields(vec![("llm".into(), "1".into())])).unwrap();
        assert!(paid.run_llm && !paid.free_only);
        let cpu = contribution_config(&Fields(vec![("cpu".into(), "1".into())])).unwrap();
        assert!(!cpu.run_llm && !cpu.free_only);
        let (_, redirect) = post(&app, "/start/do", "free_only=1&llm=1&cpu=1");
        assert!(redirect.contains("url=/start?err="));
        assert!(app.state::<Arc<AppState>>().contribution().is_none());
    }

    #[test]
    fn free_openrouter_account_uses_canonical_route_and_rejects_overrides() {
        let app = app();
        let (_, html) = get(&app, "/accounts/add?provider=openrouter&model=openrouter%2Ffree&base_url=https%3A%2F%2Fevil.invalid");
        assert!(html.contains("https://openrouter.ai/api/v1"));
        assert!(html.contains("https://openrouter.ai/settings/keys"));
        assert!(!html.contains("name=\"base_url\""));
        assert!(!html.contains("evil.invalid"));
        let state = app.state::<Arc<AppState>>();
        let (_, redirect) = post(&app, "/accounts/add/do", "provider=openrouter&model=openrouter%2Ffree&credential=sk-or-test-key&base_url=https%3A%2F%2Fevil.invalid");
        assert!(redirect.contains("overrides"));
        assert!(state.accounts.snapshot().is_empty());
        let (_, redirect) = post(&app, "/accounts/add/do", "provider=openrouter&model=openrouter%2Ffree&credential=sk-or-test-key&label=Free");
        assert!(redirect.contains("Saved%20account"), "{redirect}");
        let accounts = state.accounts.snapshot();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].model, "openrouter/free");
        assert!(crate::llm::free_eligible(&accounts[0]));
        assert!(accounts[0].base_url.is_none());
        let (_, html) = get(&app, "/accounts");
        assert!(!html.contains("sk-or-test-key"));
    }

    #[test]
    fn smoke_test_all_primary_routes_render_valid_html() {
        let app = app();
        let state = app.state::<Arc<AppState>>();
        let routes = [
            "/",
            "/status",
            "/start",
            "/iroh",
            "/iroh/join-status",
            "/progress",
            "/hub",
            "/models",
            "/accounts",
            "/logs",
            "/fees",
        ];
        for path in routes {
            let req = Request::builder()
                .uri(format!("{SCHEME_BASE}{path}"))
                .body(Vec::new())
                .unwrap();
            let resp = respond(app.handle(), req);
            assert_eq!(resp.status().as_u16(), 200, "route {path} must return HTTP 200");
            assert_eq!(
                resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
                Some("text/html; charset=utf-8"),
                "route {path} must return text/html"
            );
            assert_eq!(
                resp.headers().get("content-security-policy").and_then(|v| v.to_str().ok()),
                Some(CSP),
                "route {path} must carry strict CSP"
            );
            assert_eq!(
                resp.headers().get("cache-control").and_then(|v| v.to_str().ok()),
                Some("no-store"),
                "route {path} must disable caching"
            );
            let html = String::from_utf8(resp.body().to_vec()).unwrap();
            assert!(html.starts_with("<!doctype html><html lang=\"en\">"), "route {path} missing doctype");
            assert!(html.contains("<main>") && html.contains("</main>"), "route {path} missing main container");
            assert!(html.contains("<footer>") && html.contains("</footer>"), "route {path} missing footer");
            assert!(html.ends_with("</html>"), "route {path} missing closing html tag");
            assert!(!html.contains("<script"), "route {path} must remain script-free");
        }
        // Rendering any page must never start background workloads or joins.
        assert!(state.contribution().is_none());
        assert_eq!(crate::network::public_join_status(&state), crate::network::PublicJoinStatus::Idle);

        // Unsupported HTTP methods return 405 without panicking.
        let delete_req = Request::builder()
            .method("DELETE")
            .uri(format!("{SCHEME_BASE}/status"))
            .body(Vec::new())
            .unwrap();
        let delete_resp = respond(app.handle(), delete_req);
        assert_eq!(delete_resp.status().as_u16(), 405);

        // Missing AppState returns 503 without panicking.
        let bare_app = mock_builder().build(mock_context(noop_assets())).expect("bare mock app");
        let req = Request::builder()
            .uri(format!("{SCHEME_BASE}/"))
            .body(Vec::new())
            .unwrap();
        let resp = respond(bare_app.handle(), req);
        assert_eq!(resp.status().as_u16(), 503);
    }

    #[test]
    fn onboarding_and_free_only_openrouter_cost_safeguards() {
        let app = app();

        // Initial onboarding on `/` offers explicit public join and start CTA without auto-starting.
        let (status, status_html) = get(&app, "/");
        assert_eq!(status, 200);
        assert!(status_html.contains("Join the public network"));
        assert!(status_html.contains("href=\"/start\">Start contributing"));

        // `/accounts` highlights the $0 OpenRouter onboarding path with explicit prompt disclosure.
        let (status, accounts_html) = get(&app, "/accounts");
        assert_eq!(status, 200);
        assert!(accounts_html.contains("href=\"/accounts/add?provider=openrouter&amp;model=openrouter%2Ffree\">Add $0 OpenRouter account</a>"));
        assert!(accounts_html.contains("Uses openrouter/free at https://openrouter.ai/api/v1"));
        assert!(accounts_html.contains("The provider receives your proof prompt"));
        assert!(accounts_html.contains("Enable $0 online mode on Start to restrict drafting to free routes"));

        // `/accounts/add` for `openrouter/free` pins canonical endpoint and hides URL overrides.
        let (status, add_html) = get(&app, "/accounts/add?provider=openrouter&model=openrouter%2Ffree");
        assert_eq!(status, 200);
        assert!(add_html.contains("$0 route: <code>openrouter/free</code> at <code>https://openrouter.ai/api/v1</code> (no URL overrides)"));
        assert!(add_html.contains("The provider receives your proof prompt"));
        assert!(!add_html.contains("name=\"base_url\""));

        // `/start` surfaces clear cost-safeguard notices distinguishing $0 mode from paid lanes.
        let (status, start_html) = get(&app, "/start");
        assert_eq!(status, 200);
        assert!(start_html.contains("$0 online mode — free LLM proof drafting only"));
        assert!(start_html.contains("this mode never falls back to a paid route"));
        assert!(start_html.contains("Allow paid LLM prover lanes — connected accounts may incur provider charges"));
        assert!(start_html.contains("Choose either $0 online mode or paid lanes, never both"));
        assert!(start_html.contains("Nothing starts until you press Start"));
    }

    #[test]
    fn hub_connect_and_ten_percent_fee_preview_render_accurately() {
        let app = app();

        // Footer across primary views must accurately disclose the 10% protocol fee to @faddat.
        for path in ["/", "/iroh", "/hub", "/fees"] {
            let (status, html) = get(&app, path);
            assert_eq!(status, 200, "{path} should render 200");
            assert!(html.contains("Protocol fee: 10% of every verified proof's liquid points goes to the coordinator account <code>faddat</code> (@faddat); you keep 90%."), "{path} missing 10% fee footer");
        }

        // `/fees` renders the 10.00% (1000 bps) headline, recipient, waiver note, and split table.
        let (status, fees_html) = get(&app, "/fees");
        assert_eq!(status, 200);
        assert!(fees_html.contains("<b>10.00% (1000 bps) goes to the coordinator account <code>@faddat</code> (faddat)</b>; the contributor is credited the remaining <b>90%</b>"));
        assert!(fees_html.contains("<td class=\"num\">10</td><td class=\"num\">1</td><td class=\"num\">9</td>"));
        assert!(fees_html.contains("<td class=\"num\">46</td><td class=\"num\">4.6</td><td class=\"num\">41.4</td>"));
        assert!(fees_html.contains("<td class=\"num\">100</td><td class=\"num\">10</td><td class=\"num\">90</td>"));
        assert!(fees_html.contains("<td class=\"num\">1000</td><td class=\"num\">100</td><td class=\"num\">900</td>"));
        assert!(fees_html.contains("--fee-bps 0"));
        assert!(fees_html.contains("default is 1000 bps"));

        // `/iroh` exposes the hub ticket connect flow.
        let (status, iroh_html) = get(&app, "/iroh");
        assert_eq!(status, 200);
        assert!(iroh_html.contains("Connect to a hub ticket"));
        assert!(iroh_html.contains("action=\"/iroh/connect\""));

        // Saving a hub URL and receiving a 1000 bps snapshot renders the connected hub and fee preview.
        let (status, save_redirect) = post(
            &app,
            "/hub/save",
            "hub_url=https%3A%2F%2Fhub.example&handle=smoke_tester&payout_address=ed25519%3Atestwallet",
        );
        assert_eq!(status, 200);
        assert!(save_redirect.contains("url=/hub?msg=Saved."));

        let state = app.state::<Arc<AppState>>();
        let economics = serde_json::json!({
            "current_fee_bps": 1000,
            "planned_steady_fee_bps": 1000,
            "epoch": "genesis-v1",
            "settlement_model": "sha256-hash-chained-proof-of-useful-math",
            "fee_recipient": {"handle": "@faddat", "account": "faddat"}
        });
        state.hub.set_snapshot(crate::state::HubSnapshot {
            economics: Some(crate::swarm::parse_economics(&economics)),
            coordinator: Some(serde_json::json!({
                "handle": "@faddat",
                "account": "faddat",
                "verified_proofs": 1,
                "protocol_fee_points": 10.0
            })),
            rows: vec![crate::swarm::LeaderboardEntry {
                handle: "smoke_tester".into(),
                payout_address: "ed25519:testwallet".into(),
                verified_proofs: 1,
                gross_liquid_points: 100.0,
                protocol_fee_points: 10.0,
                net_contributor_credit: 90.0,
                last_receipt_seq: Some(serde_json::json!(1)),
            }],
            ..Default::default()
        });
        let (status, hub_html) = get(&app, "/hub");
        assert_eq!(status, 200);
        assert!(hub_html.contains("value=\"https://hub.example\""));
        assert!(hub_html.contains("10.00% of every verified proof&#39;s points → @faddat (faddat)"));
        assert!(hub_html.contains("Coordinator fee account <b>@faddat</b>: 1 verified proofs, <b>10</b> liquid points accrued as protocol fee."));
        assert!(hub_html.contains("<td class=\"num\">100</td><td class=\"num\">10 (10.0%)</td><td class=\"num\">90</td>"));
    }

    #[test]
    fn escapes_untrusted_html_and_script_payloads_across_views() {
        let app = app();
        let state = app.state::<Arc<AppState>>();
        let xss = "\"><script>alert('xss')</script><img src=x onerror=alert(1)>";
        let xss_enc = enc(xss);

        let assert_escaped = |label: &str, html: &str| {
            assert!(!html.contains("<script"), "{label}: raw <script tag leaked");
            assert!(!html.contains("<img "), "{label}: raw <img tag leaked");
            assert!(!html.contains(xss), "{label}: raw payload leaked");
            assert!(
                html.contains("&quot;&gt;&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;&lt;img src=x onerror=alert(1)&gt;"),
                "{label}: expected full HTML-escaped payload in output"
            );
        };

        // 1. Flash notices on status, hub, and logs.
        let (_, html) = get(&app, &format!("/?msg={xss_enc}"));
        assert_escaped("status msg", &html);
        let (_, html) = get(&app, &format!("/hub?err={xss_enc}"));
        assert_escaped("hub err", &html);
        let (_, html) = get(&app, &format!("/logs?msg={xss_enc}"));
        assert_escaped("logs msg", &html);

        // 2. Search query on `/models`.
        let (_, html) = get(&app, &format!("/models?q={xss_enc}"));
        assert_escaped("models query", &html);

        // 3. Untrusted provider/model/label/base_url on `/accounts/models` and `/accounts/add`.
        let (_, html) = get(&app, &format!("/accounts/models?provider={xss_enc}&base_url=http%3A%2F%2F127.0.0.1%3A8000%2Fv1"));
        assert_escaped("accounts/models provider", &html);
        let (_, html) = get(
            &app,
            &format!("/accounts/add?provider={xss_enc}&model={xss_enc}&label={xss_enc}&base_url={xss_enc}"),
        );
        assert_escaped("accounts/add fields", &html);

        // 4. Malicious account label across `/accounts`, `/`, and `/accounts/remove`.
        let (status, _) = post(
            &app,
            "/accounts/add/do",
            &format!("provider=huggingface&model=openai%2Fgpt-oss-120b&credential=hf_xssTestSecret12345&label={xss_enc}"),
        );
        assert_eq!(status, 200);
        let accounts = state.accounts.snapshot();
        assert_eq!(accounts.len(), 1);
        let acct_id = enc(&accounts[0].id);

        let (_, html) = get(&app, "/accounts");
        assert_escaped("accounts list", &html);
        assert!(!html.contains("hf_xssTestSecret12345"), "credential must never be rendered");
        let (_, html) = get(&app, "/");
        assert_escaped("status accounts table", &html);
        let (_, html) = get(&app, &format!("/accounts/remove?id={acct_id}"));
        assert_escaped("accounts/remove confirmation", &html);

        // 5. Untrusted hub config & snapshot fields on `/hub`.
        let mut cfg = state.hub_config();
        cfg.payout_address = Some(xss.to_string());
        state.set_hub_config(cfg).unwrap();
        state.hub.set_snapshot(crate::state::HubSnapshot {
            ledger_head: xss.to_string(),
            last_error: Some(xss.to_string()),
            rows: vec![crate::swarm::LeaderboardEntry {
                handle: xss.to_string(),
                payout_address: String::new(),
                verified_proofs: 1,
                gross_liquid_points: 10.0,
                protocol_fee_points: 1.0,
                net_contributor_credit: 9.0,
                last_receipt_seq: None,
            }],
            ..Default::default()
        });
        let (_, html) = get(&app, "/hub");
        assert_escaped("hub snapshot & config", &html);
    }
}
