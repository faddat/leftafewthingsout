//! LeftAFewThingsOut — Tauri backend (Android, iOS, macOS, Windows, Linux/Flatpak).
//!
//! Frontend: script-free pages rendered in Rust over the private `lts://` protocol
//! (`ui.rs` / `dashboard.rs`), with the embedded `../ui/index.html` as a fallback link —
//! no JavaScript, no npm. This crate provides everything a webview cannot do itself: the
//! exact CPU/GPU hunters, the OS keychain for BYO-LLM keys, the multi-account LLM prover
//! across the Artificial Analysis catalog, the hub clients and the embedded Iroh QUIC mesh
//! (`crates/iroh-mesh`).

pub use last_math_core::catalog;
use last_math_core::{accounts, actions, auth, compute, fees, gpu, hunter, llm, mesh, network, pkce, prover, secrets, state, swarm};
mod commands;
mod dashboard;
mod ui;

fn with_runtime<T>(call: impl FnOnce() -> T) -> T {
    let handle = tauri::async_runtime::handle();
    let _guard = handle.inner().enter();
    call()
}

use std::sync::Arc;

use tauri::{Manager, Url, WebviewWindow};

/// iOS / Android entry point (Tauri sets `cfg(mobile)` at build time).
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn mobile_entry_point() {
    run();
}

pub fn run() {
    tauri::Builder::default()
        .register_uri_scheme_protocol("lts", |context, request| dashboard::respond(context.app_handle(), request))
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_log::Builder::new().level(log::LevelFilter::Info).build())
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::hunter_start,
            commands::hunter_stop,
            commands::hunter_stats,
            commands::hunter_set_cursors,
            commands::hunter_set_duty,
            commands::hunter_take_hits,
            commands::gpu_probe,
            commands::gpu_dispatch,
            commands::secrets_backend,
            commands::secret_set,
            commands::secret_get,
            commands::secret_delete,
            commands::fees_split,
            commands::iroh_status,
            commands::iroh_connect,
            commands::iroh_probe,
            commands::iroh_disconnect,
            commands::iroh_gateway,
            commands::iroh_http,
            commands::ticket_info,
        ])
        .setup(|app| {
            use tauri_plugin_deep_link::DeepLinkExt;

            let data_dir = app.path().app_data_dir()?;
            let state = state::AppState::new(data_dir)?;
            let secret_backend = state.secret_backend.kind.to_string();
            // Managed as an `Arc` so background tasks (lanes, hub refresher, deep links) get a
            // `'static` handle; commands use `State<'_, Arc<AppState>>` which derefs.
            app.manage(Arc::new(state));

            // Deep links: `leftafewthingsout://connect?…` swarm invites and `://oauth/callback`.
            // On mobile the scheme is declared in Info.plist / AndroidManifest (tauri.conf.json
            // `plugins.deep-link.mobile`); on desktop we register at runtime.
            #[cfg(desktop)]
            {
                #[cfg(not(target_os = "linux"))]
                let _ = app.deep_link().register_all();
            }
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                let urls: Vec<String> = event.urls().into_iter().map(|u| u.to_string()).collect();
                for u in &urls {
                    log::info!("deep link received: {}", redact_url(u));
                }
                // Script-free UI has no event consumer. OAuth completion and
                // connect handling stay in Rust; never broadcast raw callbacks.
                handle_deep_links(&handle, urls);
            });

            commands::spawn_hunter_pump(app.handle().clone());
            commands::spawn_gpu_probe(app.handle().clone());
            let shared = app.state::<Arc<state::AppState>>();
            with_runtime(|| network::spawn_hub_refresher(Arc::downgrade(shared.inner())));
            log::info!(
                "LeftAFewThingsOut {} on {} ({}); secrets stored via {}; {} AA models",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH,
                secret_backend,
                catalog::model_count()
            );
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// OAuth callbacks and `connect` invites arrive as deep links; finish them in Rust and bring
/// the window to the page that shows the result.
fn handle_deep_links(app: &tauri::AppHandle, urls: Vec<String>) {
    let Some(state) = app.try_state::<Arc<state::AppState>>() else { return };
    let shared = state.inner().clone();
    let accounts = state.accounts.clone();
    let window = app.get_webview_window("main");
    for u in urls {
        let lower = u.to_ascii_lowercase();
        if lower.starts_with("leftafewthingsout://oauth/callback") {
            let (accounts, window) = (accounts.clone(), window.clone());
            tauri::async_runtime::spawn(async move {
                let r = tokio::task::spawn_blocking(move || ui::complete_oauth(&accounts, u)).await.unwrap_or_else(|e| Err(e.to_string()));
                let target = match r {
                    Ok(l) => format!("/accounts?msg={}", ui::enc(&format!("Signed in: {l}"))),
                    Err(e) => format!("/accounts?err={}", ui::enc(&e)),
                };
                navigate(window.as_ref(), &target);
            });
        } else if lower.starts_with("leftafewthingsout://connect") {
            let (shared, window) = (shared.clone(), window.clone());
            tauri::async_runtime::spawn(async move {
                let target = match network::connect(&shared, &u, "auto", false).await {
                    Ok(network::ConnectOutcome::DirectHttpSaved) => "/hub?msg=Hub+URL+saved".into(),
                    Ok(_) => "/iroh?msg=Connected+over+Iroh".into(),
                    Err(e) => format!("/iroh?err={}", ui::enc(&e)),
                };
                navigate(window.as_ref(), &target);
            });
        }
    }
}

fn navigate(window: Option<&WebviewWindow>, path: &str) {
    if let Some(w) = window {
        let base = ui::SCHEME_BASE;
        match Url::parse(&format!("{base}{path}")) {
            Ok(url) => {
                let _ = w.navigate(url);
            }
            Err(_) => log::warn!("cannot navigate to application result page"),
        }
    }
}

/// Log only a fixed event classification, never any caller-provided URL text.
/// Queries can contain duplicate or encoded names, nested invites, or secrets
/// under arbitrary keys; selective string replacement cannot safely redact them.
fn redact_url(u: &str) -> String {
    let Ok(url) = Url::parse(u) else {
        return "unrecognized deep link (details withheld)".into();
    };
    if url.scheme() != "leftafewthingsout" {
        return "unrecognized deep link (details withheld)".into();
    }
    match (url.host_str(), url.path()) {
        (Some("connect"), "" | "/") => "connect invite (details withheld)",
        (Some("oauth"), "/callback") => "OAuth callback (details withheld)",
        _ => "unrecognized deep link (details withheld)",
    }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_connect_without_url_values() {
        for input in [
            "leftafewthingsout://connect?ticket=fixture-one&ticket=fixture-two",
            "leftafewthingsout://connect?ti%63ket=fixture-encoded&label=fixture-label",
            "leftafewthingsout://connect?hub=https%3A%2F%2Ffixture.invalid%2F%3Fticket%3Dnested",
            "leftafewthingsout://fixture-user:fixture-password@connect#fixture-fragment",
        ] {
            assert_eq!(redact_url(input), "connect invite (details withheld)");
        }
    }

    #[test]
    fn classifies_oauth_without_codes_or_unknown_parameters() {
        assert_eq!(
            redact_url("leftafewthingsout://oauth/callback?code=fixture-one&code=fixture-two&co%64e=fixture-three&state=fixture-state#fixture-fragment"),
            "OAuth callback (details withheld)"
        );
    }

    #[test]
    fn never_echoes_unknown_or_malformed_url_parts() {
        for input in [
            "not a URL containing fixture-private-value",
            "https://fixture.invalid/private?ticket=fixture-ticket",
            "leftafewthingsout://fixture-private-host/fixture-private-path",
            "leftafewthingsout://connect/fixture-private-path?ticket=fixture-ticket",
            "leftafewthingsout://[malformed",
        ] {
            assert_eq!(redact_url(input), "unrecognized deep link (details withheld)");
        }
    }
}
