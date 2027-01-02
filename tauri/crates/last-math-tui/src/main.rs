//! Explicit-action terminal frontend. Startup and snapshots never contact providers/hubs.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
use last_math_core::{
    actions, catalog, compute, fees, llm,
    mesh::MeshStatus,
    network,
    prover::{ContributionConfig, ScaleId, Stats},
    state::AppState,
};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliOptions {
    show_help: bool,
    snapshot_only: bool,
    data_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StartRequest {
    scale: ScaleId,
    free_only: bool,
    run_llm: bool,
    run_cpu: bool,
    run_gpu: bool,
}

impl From<StartRequest> for ContributionConfig {
    fn from(req: StartRequest) -> Self {
        Self {
            scale: req.scale,
            free_only: req.free_only,
            run_llm: req.run_llm,
            run_cpu: req.run_cpu,
            run_gpu: req.run_gpu,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum ReplCommand {
    Help,
    Status,
    JoinPublic,
    Register { handle: String },
    Smoke { index: String, free_only: bool },
    Accounts,
    Models { filter: String },
    FeesSchedule,
    FeesSplit { points: f64 },
    Logs { count: usize },
    Refresh,
    Connect { path: String, mode: &'static str },
    Stop,
    Quit,
    Start(StartRequest),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TransportSummary {
    path: &'static str,
    rtt_ms: Option<u64>,
    reconnect_count: u64,
}

impl TransportSummary {
    fn from_mesh(mesh: &MeshStatus) -> Self {
        if let Ok(value) = serde_json::to_value(mesh) {
            return transport_summary_from_value(&value);
        }
        let path = if !mesh.connected {
            "disconnected"
        } else if mesh.relay_urls.is_empty() {
            "direct"
        } else {
            "relay"
        };
        Self {
            path,
            rtt_ms: mesh.last_latency_ms,
            reconnect_count: 0,
        }
    }
}

fn transport_summary_from_value(mesh_json: &Value) -> TransportSummary {
    let connected = mesh_json
        .get("connected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let diag = mesh_json
        .get("transport_diagnostics")
        .or_else(|| mesh_json.get("diagnostics"))
        .or_else(|| mesh_json.get("transport").filter(|v| v.is_object()));

    let get_field = |key: &str| {
        diag.and_then(|d| d.get(key))
            .or_else(|| mesh_json.get(key))
    };

    let is_direct = get_field("is_direct").and_then(Value::as_bool);
    let is_relay = get_field("is_relay").and_then(Value::as_bool);
    let explicit_kind = get_field("transport")
        .and_then(Value::as_str)
        .or_else(|| get_field("transport_kind").and_then(Value::as_str))
        .or_else(|| get_field("path").and_then(Value::as_str));

    let path = if is_direct == Some(true) {
        "direct"
    } else if is_relay == Some(true) {
        "relay"
    } else if let Some(kind) = explicit_kind {
        match kind.to_ascii_lowercase().as_str() {
            "direct" => "direct",
            "relay" => "relay",
            "custom" => "custom",
            "disconnected" => "disconnected",
            _ if connected => "unknown",
            _ => "disconnected",
        }
    } else if !connected {
        "disconnected"
    } else if mesh_json
        .get("relay_urls")
        .and_then(Value::as_array)
        .is_some_and(|urls| !urls.is_empty())
    {
        "relay"
    } else {
        "direct"
    };

    let rtt_ms = get_field("rtt_ms")
        .and_then(Value::as_u64)
        .or_else(|| mesh_json.get("last_latency_ms").and_then(Value::as_u64));
    let reconnect_count = get_field("reconnect_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    TransportSummary {
        path,
        rtt_ms,
        reconnect_count,
    }
}

fn parse_cli_args<I>(args: I, default_data_dir: PathBuf) -> Result<CliOptions, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut snapshot_only = false;
    let mut data_dir = default_data_dir;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--help" || arg == "-h" {
            return Ok(CliOptions {
                show_help: true,
                snapshot_only,
                data_dir,
            });
        } else if arg == "--snapshot" {
            snapshot_only = true;
        } else if arg == "--data-dir" {
            data_dir = iter
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| "--data-dir requires a path".to_string())?;
        } else {
            return Err("Unknown option. Use --help.".to_string());
        }
    }
    Ok(CliOptions {
        show_help: false,
        snapshot_only,
        data_dir,
    })
}

fn parse_start_args(args: &[&str]) -> Result<StartRequest, &'static str> {
    let Some(mode) = args.first().copied() else {
        return Err(
            "Usage: start cpu|gpu|llm|all [eco|turbo|big_way] [--free-only|--allow-spend]",
        );
    };
    let (mut run_cpu, mut run_gpu, mut run_llm) = (false, false, false);
    match mode {
        "cpu" => run_cpu = true,
        "gpu" => run_gpu = true,
        "llm" => run_llm = true,
        "all" => {
            run_cpu = true;
            run_gpu = true;
            run_llm = true;
        }
        _ => return Err("Unknown work mode."),
    }
    let mut scale = ScaleId::Eco;
    let mut scale_seen = false;
    let mut spending = false;
    let mut free_only = false;
    for arg in args.get(1..).unwrap_or_default() {
        match *arg {
            "--allow-spend" => spending = true,
            "--free-only" => free_only = true,
            "eco" | "turbo" | "big_way" if !scale_seen => {
                scale = match *arg {
                    "eco" => ScaleId::Eco,
                    "turbo" => ScaleId::Turbo,
                    _ => ScaleId::BigWay,
                };
                scale_seen = true;
            }
            _ => return Err("Invalid start options."),
        }
    }
    if free_only && (spending || !run_llm) {
        return Err("Use --free-only with llm or all, without --allow-spend.");
    }
    if run_llm && !spending && !free_only {
        return Err(
            "Choose --free-only for free online inference via OpenRouter or --allow-spend to authorize charges.",
        );
    }
    Ok(StartRequest {
        scale,
        free_only,
        run_llm,
        run_cpu,
        run_gpu,
    })
}

fn parse_repl_command(line: &str) -> Result<Option<ReplCommand>, &'static str> {
    let words = line.split_whitespace().collect::<Vec<_>>();
    if words.is_empty() {
        return Ok(None);
    }
    let cmd = match words.as_slice() {
        ["help"] => ReplCommand::Help,
        ["status"] => ReplCommand::Status,
        ["join-public"] => ReplCommand::JoinPublic,
        ["register", handle] => ReplCommand::Register {
            handle: (*handle).to_string(),
        },
        ["smoke", index, flag @ ("--allow-spend" | "--free-only")] => ReplCommand::Smoke {
            index: (*index).to_string(),
            free_only: *flag == "--free-only",
        },
        ["smoke", ..] => {
            return Err(
                "Usage: smoke ACCOUNT --free-only|--allow-spend (one call; provider charges may apply).",
            );
        }
        ["accounts"] => ReplCommand::Accounts,
        ["models"] => ReplCommand::Models {
            filter: String::new(),
        },
        ["models", filter] => ReplCommand::Models {
            filter: (*filter).to_string(),
        },
        ["fees"] => ReplCommand::FeesSchedule,
        ["fees", points] => match points.parse::<f64>() {
            Ok(p) if p.is_finite() && p >= 0.0 => ReplCommand::FeesSplit { points: p },
            _ => return Err("Enter finite nonnegative points."),
        },
        ["logs"] => ReplCommand::Logs { count: 20 },
        ["logs", count] => match count.parse::<usize>() {
            Ok(n) if n <= 400 => ReplCommand::Logs { count: n },
            _ => return Err("Log count must be 0–400."),
        },
        ["refresh"] => ReplCommand::Refresh,
        ["connect", path] => ReplCommand::Connect {
            path: (*path).to_string(),
            mode: "lafto",
        },
        ["connect", path, "lafto"] => ReplCommand::Connect {
            path: (*path).to_string(),
            mode: "lafto",
        },
        ["connect", path, "dumbpipe"] => ReplCommand::Connect {
            path: (*path).to_string(),
            mode: "dumbpipe",
        },
        ["stop"] => ReplCommand::Stop,
        ["quit"] | ["exit"] => ReplCommand::Quit,
        ["start", rest @ ..] => ReplCommand::Start(parse_start_args(rest)?),
        _ => return Err("Unknown command. Type help; credentials are not accepted here."),
    };
    Ok(Some(cmd))
}

fn help() {
    println!("lts-tui [--data-dir PATH] [--snapshot]\n\nCommands:\n  status                  Local status; never refreshes the network\n  accounts                Redacted account metadata; no credential reads\n  smoke ACCOUNT --free-only|--allow-spend\n                          One provider call; 128 output tokens, charges may apply.\n  models [FILTER]         Embedded model catalog (no live prices)\n  fees [POINTS]           Local accounting schedule; not a payout promise\n  logs [COUNT]            Recent event classifications; raw text withheld\n  start cpu|gpu|llm|all [eco|turbo|big_way] [--free-only|--allow-spend]\n                          LLM/all requires one flag. --free-only sends proof prompts\n                          to free OpenRouter models. --allow-spend permits charges.\n  join-public             Connect to the public proof gateway without registering\n  connect FILE [MODE]     Read a private invite file; explicit connection\n                          MODE is lafto (default) or dumbpipe\n  register HANDLE         Register on connected hub (public handle and provider names)\n  refresh                 Explicitly refresh configured hub data\n  stop                    Stop this process's contribution\n  help                    Show this help\n  quit                    Stop this process's contribution and exit\n\nNo work, network connection, model invocation, or GPU probe starts automatically.\nDo not enter credentials here. Configure accounts with the account-management UI.\nThis terminal controls its own process, not another running GUI instance.");
}

fn terminal(text: &str) -> String {
    text.chars()
        .take(180)
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

fn account_rows(accounts: &[last_math_core::accounts::Account]) -> Vec<Value> {
    let models = catalog::models();
    accounts
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let model = models
                .iter()
                .find(|m| {
                    m["routes"].as_array().is_some_and(|rs| {
                        rs.iter().any(|r| {
                            r["providerId"].as_str() == Some(&a.provider_id)
                                && r["apiModelId"].as_str() == Some(&a.model)
                        })
                    })
                })
                .and_then(|m| m["name"].as_str())
                .unwrap_or("[custom model hidden]");
            json!({
                "account": i + 1,
                "free_eligible": llm::free_eligible(a),
                "identity": "[redacted]",
                "provider": catalog::provider_name(&a.provider_id)
                    .map(|s| terminal(&s))
                    .unwrap_or_else(|| "[custom provider hidden]".into()),
                "model": terminal(model),
                "enabled": a.enabled,
                "cooldown_until_ms": a.cooldown_until_ms,
                "tokens_used": a.tokens_used,
                "drafted": a.drafted_count,
                "verified": a.verified_count
            })
        })
        .collect()
}

fn snapshot_from_parts(
    running: bool,
    stats: &Stats,
    mesh: &MeshStatus,
    accounts: &[last_math_core::accounts::Account],
    hub_configured: bool,
) -> Value {
    let transport = TransportSummary::from_mesh(mesh);
    json!({
        "scope": "local process; no live network refresh",
        "free_only": stats.config.as_ref().is_some_and(|cfg| cfg.free_only),
        "running": running,
        "llm_lanes": stats.llm_lanes,
        "drafted": stats.llm_drafted,
        "verified": stats.llm_verified,
        "llm_tokens": stats.llm_tokens,
        "cpu_tested": stats.cpu_tested,
        "gpu_tested": stats.gpu_tested,
        "cpu_status": stats.cpu_status,
        "gpu_status": stats.gpu_status,
        "hits": stats.hits,
        "hits_reported": stats.hits_reported,
        "has_error": stats.last_error.is_some(),
        "mesh_online": mesh.online,
        "mesh_connected": mesh.connected,
        "transport_path": transport.path,
        "transport_rtt_ms": transport.rtt_ms,
        "transport_reconnects": transport.reconnect_count,
        "accounts": account_rows(accounts),
        "catalog_models": catalog::model_count(),
        "fee_bps": fees::FEE_BPS,
        "hub_configured": hub_configured
    })
}

fn snapshot(state: &Arc<AppState>) -> Value {
    let shared = actions::status_snapshot(state);
    let stats = shared.stats.as_ref().cloned().unwrap_or_default();
    snapshot_from_parts(
        shared.running,
        &stats,
        &shared.mesh,
        &shared.accounts,
        state.hub_url().is_some(),
    )
}

fn format_status(s: &Value) -> String {
    let mut out = String::new();
    if s["running"] == true {
        if s["free_only"] == true {
            if s["llm_lanes"] == 0 {
                out.push_str("$0 drafting stopped. Check account or quota and restart.\n");
            } else {
                out.push_str("$0 online inference via OpenRouter\n");
            }
        }
        let cpu_status = terminal(s["cpu_status"].as_str().unwrap_or("unknown"));
        let gpu_status = terminal(s["gpu_status"].as_str().unwrap_or("unknown"));
        out.push_str(&format!("CPU {cpu_status} | GPU {gpu_status}\n"));
    }
    let transport_path = s["transport_path"]
        .as_str()
        .filter(|p| {
            matches!(
                *p,
                "direct" | "relay" | "custom" | "disconnected" | "unknown"
            )
        })
        .unwrap_or("disconnected");
    let rtt_display = match s["transport_rtt_ms"].as_u64() {
        Some(ms) => format!("{ms}ms"),
        None => "n/a".to_string(),
    };
    let reconnects = s["transport_reconnects"].as_u64().unwrap_or(0);
    out.push_str(&format!(
        "\nLOCAL STATUS  running={}  hub configured={}  mesh connected={}\nTransport: path={}  rtt={}  reconnects={}\nWork: CPU={} GPU={} | LLM lanes={} tokens={} drafts={} verified={}\nHits: {} (reported {}) | account count={} | error present={}\n",
        s["running"],
        s["hub_configured"],
        s["mesh_connected"],
        transport_path,
        rtt_display,
        reconnects,
        s["cpu_tested"],
        s["gpu_tested"],
        s["llm_lanes"],
        s["llm_tokens"],
        s["drafted"],
        s["verified"],
        s["hits"],
        s["hits_reported"],
        s["accounts"].as_array().map_or(0, Vec::len),
        s["has_error"]
    ));
    out
}

fn status(state: &Arc<AppState>) {
    print!("{}", format_status(&snapshot(state)));
}

fn classify_log_event(line: &str) -> &'static str {
    let text = line.to_lowercase();
    if text.contains("error") || text.contains("failed") {
        "error"
    } else if text.contains("429") || text.contains("rate limit") {
        "rate limit"
    } else if text.contains("verified") {
        "verification"
    } else if text.contains("draft") {
        "draft"
    } else if text.contains("lease") {
        "lease"
    } else if text.contains("gpu") {
        "GPU activity"
    } else if text.contains("cpu") {
        "CPU activity"
    } else if text.contains("start") {
        "started"
    } else if text.contains("stop") {
        "stopped"
    } else {
        "activity"
    }
}

fn format_log_line(ts: u64, line: &str) -> String {
    let event = classify_log_event(line);
    format!("{ts}  {event}  [raw message withheld]")
}

fn logs(state: &AppState, count: usize) {
    if let Some(c) = state.contribution() {
        let lines = c.log.snapshot();
        for (ts, line) in lines.iter().skip(lines.len().saturating_sub(count)) {
            println!("{}", format_log_line(*ts, line));
        }
        if lines.is_empty() {
            println!("No events in this process.");
        }
    } else {
        println!("No contribution log in this process.");
    }
}

fn models(filter: &str) {
    let filter = filter.to_lowercase();
    let mut shown = 0;
    for m in catalog::models() {
        let name = m["name"]
            .as_str()
            .or_else(|| m["slug"].as_str())
            .unwrap_or("unnamed");
        if !name.to_lowercase().contains(&filter) {
            continue;
        }
        let routes = m["routes"].as_array().map_or(0, |r| {
            r.iter().filter(|r| r["apiModelId"].is_string()).count()
        });
        println!("{:<55} routes={routes}", terminal(name));
        shown += 1;
    }
    println!("{shown} embedded catalog entries; current availability/prices not checked.");
}

// Invite content is never printed; only a filesystem path appears in command input.
fn private_invite(path: &str) -> Result<String, ()> {
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        #[cfg(target_os = "macos")]
        let nofollow = 0x100;
        #[cfg(target_os = "linux")]
        let nofollow = 0x20000;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let nofollow = 0;
        if nofollow == 0 {
            return Err(());
        }
        let meta = std::fs::symlink_metadata(path).map_err(|_| ())?;
        if !meta.is_file()
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
            || meta.len() > 16384
        {
            return Err(());
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nofollow)
            .open(path)
            .map_err(|_| ())?;
        let opened = file.metadata().map_err(|_| ())?;
        if !opened.is_file()
            || opened.mode() & 0o7777 != 0o600
            || opened.nlink() != 1
            || opened.ino() != meta.ino()
            || opened.dev() != meta.dev()
        {
            return Err(());
        }
        let mut content = String::new();
        file.take(16385)
            .read_to_string(&mut content)
            .map_err(|_| ())?;
        if content.len() > 16384 || content.trim().is_empty() {
            return Err(());
        }
        Ok(content)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(())
    }
}

async fn dispatch(state: &Arc<AppState>, line: &str) -> bool {
    let command = match parse_repl_command(line) {
        Ok(Some(cmd)) => cmd,
        Ok(None) => return true,
        Err(msg) => {
            println!("{msg}");
            return true;
        }
    };
    match command {
        ReplCommand::Help => help(),
        ReplCommand::Status => status(state),
        ReplCommand::JoinPublic => match network::begin_public_join(state) {
            Ok(attempt) => match network::join_public(state, attempt).await {
                Ok(()) => println!("Joined the public network. Use refresh to read hub data."),
                Err(message) => println!("{message}"),
            },
            Err(message) => println!("{message}"),
        },
        ReplCommand::Register { handle } => {
            if state.hub_config().node_id.is_some() {
                println!("Already registered. Manage existing credentials on the Hub page.");
            } else if !state.mesh.status().connected {
                println!("Connect to the Iroh hub first.");
            } else {
                match network::register(state, &handle, "").await {
                    Ok(_) => println!("Registered. The node credential was saved locally."),
                    Err(_) => println!("Registration failed. Check the handle and hub connection."),
                }
            }
        }
        ReplCommand::Smoke { index, free_only } => {
            if state.contribution().is_some_and(|c| c.stats().running) {
                println!("Stop contribution before a smoke call.");
                return true;
            }
            let accounts = state.accounts.snapshot();
            let Some(account) = index
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| accounts.get(n))
            else {
                println!("Choose an account number from accounts.");
                return true;
            };
            if !account.enabled || account.cooldown_until_ms > last_math_core::accounts::now_ms() {
                println!("Account is disabled or cooling down.");
                return true;
            }
            if free_only && !llm::free_eligible(account) {
                println!("Choose a free-eligible OpenRouter account.");
                return true;
            }
            let Ok(credential) = state.accounts.credential(&account.id) else {
                println!("Account credential unavailable; use account-management UI.");
                return true;
            };
            let provider = catalog::provider_name(&account.provider_id)
                .map(|s| terminal(&s))
                .unwrap_or_else(|| "[custom provider]".into());
            let result = if free_only {
                println!("Testing a free OpenRouter route.");
                llm::run_free_smoke(account, &credential).await
            } else {
                let Ok(route) = llm::resolve_route(
                    &account.provider_id,
                    &account.model,
                    account.base_url.as_deref(),
                    &credential,
                    account.auth_method,
                ) else {
                    println!("Account route unavailable; check account configuration.");
                    return true;
                };
                println!(
                    "Smoke: {provider}; one call, {} output-token limit; charges may apply.",
                    llm::SMOKE_OUTPUT_TOKENS
                );
                llm::run_llm_smoke(&route, true).await
            };
            match result {
                Ok(result) => println!(
                    "Smoke: provider={provider} status={} tokens={} elapsed_ms={}",
                    if result.answered_ok {
                        "ok"
                    } else {
                        "unexpected-or-truncated-answer"
                    },
                    result.tokens_used,
                    result.elapsed_ms
                ),
                Err(error) => println!("Smoke failed: {}", terminal(&error)),
            }
        }
        ReplCommand::Accounts => {
            for row in account_rows(&actions::status_snapshot(state).accounts) {
                println!("{row}")
            }
        }
        ReplCommand::Models { filter } => models(&filter),
        ReplCommand::FeesSchedule => println!(
            "{}\nLocal contributor accounting only; no site transfer guaranteed.",
            serde_json::to_string(&fees::schedule()).unwrap_or_default()
        ),
        ReplCommand::FeesSplit { points } => println!(
            "{}",
            serde_json::to_string(&fees::split(points, fees::FEE_BPS)).unwrap_or_default()
        ),
        ReplCommand::Logs { count } => logs(state, count),
        ReplCommand::Refresh => match network::refresh_hub(state, true).await {
            Ok(true) => println!("Hub data refreshed."),
            Ok(false) => println!("No refresh performed; check hub configuration."),
            Err(_) => println!("Hub refresh failed; details withheld."),
        },
        ReplCommand::Connect { path, mode } => match private_invite(&path) {
            Ok(invite) => match network::connect(state, &invite, mode, false).await {
                Ok(_) => println!(
                    "Connection settings applied; use status to inspect local connection state."
                ),
                Err(_) => println!("Connection failed; invite, URL and error details withheld."),
            },
            Err(()) => println!("Invite must be a nonempty UTF-8 private regular file (0600), at most 16 KiB, without symlink or multiple hard links. Supported on Linux/macOS."),
        },
        ReplCommand::Stop => {
            actions::stop_contribution(state);
            println!("Stop requested for this process.");
        }
        ReplCommand::Quit => return false,
        ReplCommand::Start(req) => {
            if state.contribution().is_some_and(|c| c.stats().running) {
                println!("Already running; stop before changing modes.");
                return true;
            }
            if req.run_gpu {
                let state_copy = Arc::clone(state);
                if tokio::task::spawn_blocking(move || compute::initialize_gpu(&state_copy))
                    .await
                    .is_err()
                    || !compute::gpu_probe(state).available
                {
                    println!("GPU initialization failed or unavailable; no work started. Choose cpu or llm explicitly to continue.");
                    return true;
                }
            }
            let free_only = req.free_only;
            let config: ContributionConfig = req.into();
            match actions::start_contribution(state, config) {
                Ok(()) => println!("Start requested. Use status or logs to inspect progress."),
                Err(_) if free_only => println!("Free start rejected. Check cooldown or enable an OpenRouter API key with openrouter/free or a :free model and no URL override."),
                Err(_) => println!("Start rejected by shared core. Check configured accounts, hub and selected mode; raw error withheld."),
            }
        }
    };
    true
}

fn main() {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!(
                "Unable to initialize terminal runtime: {}",
                terminal(&err.to_string())
            );
            std::process::exit(1);
        }
    };
    let result = runtime.block_on(run());
    // A pending blocking stdin read can outlive Ctrl-C.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    if result.is_err() {
        std::process::exit(1)
    }
}

async fn run() -> Result<(), ()> {
    let default_data_dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("com.faddat.leftafewthingsout");
    let opts = parse_cli_args(std::env::args_os().skip(1), default_data_dir).map_err(|err| {
        eprintln!("{err}");
    })?;
    if opts.show_help {
        help();
        return Ok(());
    }
    // MeshService construction is local; never call ensure_node, probe, or refresh here.
    let state = Arc::new(AppState::open_without_probe(opts.data_dir).map_err(|error| {
        if error.starts_with("Cannot lock profile.") {
            eprintln!("{error}");
        } else {
            eprintln!(
                "Unable to initialize local state. Check the profile directory and permissions."
            );
        }
    })?);
    if opts.snapshot_only {
        println!(
            "{}",
            serde_json::to_string_pretty(&snapshot(&state)).unwrap_or_else(|_| "{}".into())
        );
        tokio::task::spawn_blocking(move || drop(state))
            .await
            .map_err(|_| ())?;
        return Ok(());
    }
    println!("Last Math terminal — idle. Type help. No work starts automatically.");
    status(&state);
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    loop {
        print!("lts> ");
        let _ = io::stdout().flush();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            line = input.next_line() => match line {
                Ok(Some(line)) => {
                    if line.len() > 4096 {
                        println!("Command too long.");
                        continue;
                    }
                    if !dispatch(&state, &line).await {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    eprintln!("Input closed.");
                    break;
                }
            }
        }
    }
    actions::stop_contribution(&state);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    tokio::task::spawn_blocking(move || drop(state))
        .await
        .map_err(|_| ())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use last_math_core::{accounts::Account, llm::AuthMethod};

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cli_parses_default_snapshot_data_dir_and_help() {
        let default_dir = PathBuf::from("/tmp/default-lafto");

        let empty = parse_cli_args(os_args(&[]), default_dir.clone()).expect("default args");
        assert_eq!(
            empty,
            CliOptions {
                show_help: false,
                snapshot_only: false,
                data_dir: default_dir.clone(),
            }
        );

        let snap = parse_cli_args(
            os_args(&["--snapshot", "--data-dir", "/tmp/custom-lafto"]),
            default_dir.clone(),
        )
        .expect("snapshot + data-dir");
        assert_eq!(
            snap,
            CliOptions {
                show_help: false,
                snapshot_only: true,
                data_dir: PathBuf::from("/tmp/custom-lafto"),
            }
        );

        let help_short = parse_cli_args(os_args(&["-h"]), default_dir.clone()).expect("-h");
        assert!(help_short.show_help);
        let help_long = parse_cli_args(os_args(&["--help"]), default_dir.clone()).expect("--help");
        assert!(help_long.show_help);

        assert!(parse_cli_args(os_args(&["--data-dir"]), default_dir.clone()).is_err());
        assert!(parse_cli_args(os_args(&["--bogus"]), default_dir).is_err());
    }

    #[test]
    fn repl_parses_core_commands() {
        assert_eq!(parse_repl_command(""), Ok(None));
        assert_eq!(parse_repl_command("   \t "), Ok(None));
        assert_eq!(
            parse_repl_command("join-public"),
            Ok(Some(ReplCommand::JoinPublic))
        );
        assert_eq!(parse_repl_command("status"), Ok(Some(ReplCommand::Status)));
        assert_eq!(
            parse_repl_command("refresh"),
            Ok(Some(ReplCommand::Refresh))
        );
        assert_eq!(parse_repl_command("quit"), Ok(Some(ReplCommand::Quit)));
        assert_eq!(parse_repl_command("exit"), Ok(Some(ReplCommand::Quit)));
        assert_eq!(parse_repl_command("help"), Ok(Some(ReplCommand::Help)));
        assert_eq!(parse_repl_command("stop"), Ok(Some(ReplCommand::Stop)));
        assert_eq!(
            parse_repl_command("accounts"),
            Ok(Some(ReplCommand::Accounts))
        );
        assert_eq!(
            parse_repl_command("connect /tmp/invite"),
            Ok(Some(ReplCommand::Connect {
                path: "/tmp/invite".into(),
                mode: "lafto",
            }))
        );
        assert_eq!(
            parse_repl_command("connect /tmp/invite dumbpipe"),
            Ok(Some(ReplCommand::Connect {
                path: "/tmp/invite".into(),
                mode: "dumbpipe",
            }))
        );
        assert_eq!(
            parse_repl_command("logs"),
            Ok(Some(ReplCommand::Logs { count: 20 }))
        );
        assert_eq!(
            parse_repl_command("logs 100"),
            Ok(Some(ReplCommand::Logs { count: 100 }))
        );
        assert!(parse_repl_command("logs 401").is_err());
        assert!(parse_repl_command("unknown-cmd").is_err());
    }

    #[test]
    fn repl_parses_start_llm_free_only_and_scales() {
        assert_eq!(
            parse_repl_command("start llm --free-only"),
            Ok(Some(ReplCommand::Start(StartRequest {
                scale: ScaleId::Eco,
                free_only: true,
                run_llm: true,
                run_cpu: false,
                run_gpu: false,
            })))
        );
        assert_eq!(
            parse_repl_command("start llm turbo --free-only"),
            Ok(Some(ReplCommand::Start(StartRequest {
                scale: ScaleId::Turbo,
                free_only: true,
                run_llm: true,
                run_cpu: false,
                run_gpu: false,
            })))
        );
        assert_eq!(
            parse_repl_command("start all big_way --allow-spend"),
            Ok(Some(ReplCommand::Start(StartRequest {
                scale: ScaleId::BigWay,
                free_only: false,
                run_llm: true,
                run_cpu: true,
                run_gpu: true,
            })))
        );
        assert_eq!(
            parse_repl_command("start cpu"),
            Ok(Some(ReplCommand::Start(StartRequest {
                scale: ScaleId::Eco,
                free_only: false,
                run_llm: false,
                run_cpu: true,
                run_gpu: false,
            })))
        );
    }

    #[test]
    fn repl_rejects_mutually_exclusive_free_only_and_allow_spend() {
        assert!(parse_repl_command("start llm --free-only --allow-spend").is_err());
        assert!(parse_repl_command("start llm --allow-spend --free-only").is_err());
        assert!(parse_repl_command("start all --free-only --allow-spend").is_err());
        assert!(parse_repl_command("start cpu --free-only").is_err());
        assert!(parse_repl_command("start llm").is_err());
        assert!(parse_repl_command("start all").is_err());
        assert!(parse_repl_command("start").is_err());
        assert!(parse_repl_command("start bogus --free-only").is_err());
        assert!(parse_repl_command("start llm eco turbo --free-only").is_err());
    }

    #[test]
    fn transport_diagnostics_extract_direct_relay_rtt_and_reconnects() {
        let disconnected = TransportSummary::from_mesh(&MeshStatus::default());
        assert_eq!(
            disconnected,
            TransportSummary {
                path: "disconnected",
                rtt_ms: None,
                reconnect_count: 0,
            }
        );

        let direct_mesh = MeshStatus {
            connected: true,
            online: true,
            relay_urls: vec![],
            last_latency_ms: Some(19),
            ..MeshStatus::default()
        };
        assert_eq!(
            TransportSummary::from_mesh(&direct_mesh),
            TransportSummary {
                path: "direct",
                rtt_ms: Some(19),
                reconnect_count: 0,
            }
        );

        let relay_mesh = MeshStatus {
            connected: true,
            online: true,
            relay_urls: vec!["https://relay.example.invalid".into()],
            last_latency_ms: Some(84),
            ..MeshStatus::default()
        };
        assert_eq!(
            TransportSummary::from_mesh(&relay_mesh),
            TransportSummary {
                path: "relay",
                rtt_ms: Some(84),
                reconnect_count: 0,
            }
        );

        let nested_direct = json!({
            "connected": true,
            "relay_urls": ["https://relay.example.invalid"],
            "transport_diagnostics": {
                "transport": "direct",
                "is_direct": true,
                "is_relay": false,
                "rtt_ms": 14,
                "reconnect_count": 3
            }
        });
        assert_eq!(
            transport_summary_from_value(&nested_direct),
            TransportSummary {
                path: "direct",
                rtt_ms: Some(14),
                reconnect_count: 3,
            }
        );

        let flat_relay = json!({
            "connected": true,
            "is_relay": true,
            "rtt_ms": 67,
            "reconnect_count": 5
        });
        assert_eq!(
            transport_summary_from_value(&flat_relay),
            TransportSummary {
                path: "relay",
                rtt_ms: Some(67),
                reconnect_count: 5,
            }
        );

        let untrusted = json!({
            "connected": true,
            "transport": "sk-or-v1-leaked-secret-token"
        });
        assert_eq!(transport_summary_from_value(&untrusted).path, "unknown");
    }

    #[test]
    fn status_and_logs_surface_transport_and_keep_secrets_redacted() {
        let mesh = MeshStatus {
            node_id: Some("secret_node_id_999".into()),
            relay_urls: vec!["https://secret-relay.internal/token=supersecret".into()],
            online: true,
            connected: true,
            ticket_redacted: Some("endpoint_redacted_abc".into()),
            mode: Some("lafto".into()),
            tunnel_local: Some("127.0.0.1:17420".into()),
            gateway_ticket: Some("endpoint_secret_gateway_ticket_xyz".into()),
            gateway_target: Some("127.0.0.1:7420".into()),
            last_latency_ms: Some(42),
            last_error: Some("Bearer sk-or-v1-topsecretkey12345".into()),
            ..MeshStatus::default()
        };
        let accounts = vec![Account {
            id: "acct-sk-or-v1-account-secret".into(),
            provider_id: "custom-secret-provider".into(),
            provider_name: "Secret Provider Name".into(),
            label: "user@example.com lafto_node_token_secret".into(),
            auth_method: AuthMethod::ApiKey,
            model: "private/secret-model-id".into(),
            model_label: Some("Private Model".into()),
            base_url: Some("https://private.example/key=xyz".into()),
            enabled: true,
            cooldown_until_ms: 0,
            drafted_count: 2,
            verified_count: 1,
            tokens_used: 512,
            created_at_ms: 1,
        }];
        let stats = Stats {
            last_error: Some("Authorization: Bearer sk-or-v1-stats-secret".into()),
            ..Stats::default()
        };

        let snap = snapshot_from_parts(false, &stats, &mesh, &accounts, true);
        let snap_json = serde_json::to_string(&snap).expect("serialize snapshot");
        let rendered = format_status(&snap);

        assert!(
            rendered.contains("Transport: path=relay  rtt=42ms  reconnects=0"),
            "rendered status missing transport diagnostics: {rendered}"
        );
        for forbidden in [
            "secret_node_id_999",
            "secret-relay.internal",
            "supersecret",
            "endpoint_secret_gateway_ticket_xyz",
            "endpoint_redacted_abc",
            "sk-or-v1-topsecretkey12345",
            "sk-or-v1-account-secret",
            "Secret Provider Name",
            "lafto_node_token_secret",
            "private/secret-model-id",
            "private.example",
            "sk-or-v1-stats-secret",
        ] {
            assert!(
                !snap_json.contains(forbidden),
                "snapshot JSON leaked forbidden token {forbidden}: {snap_json}"
            );
            assert!(
                !rendered.contains(forbidden),
                "status output leaked forbidden token {forbidden}: {rendered}"
            );
        }

        let log_line = format_log_line(12345, "error: auth failed with Bearer sk-or-v1-leaked");
        assert_eq!(log_line, "12345  error  [raw message withheld]");
        assert!(!log_line.contains("sk-or-v1-leaked"));
        assert!(!log_line.contains("Bearer"));
    }

    #[test]
    fn snapshot_on_fresh_app_state_is_local_and_secret_free() {
        let dir = std::env::temp_dir().join(format!(
            "lts-tui-test-{}-{}",
            std::process::id(),
            last_math_core::accounts::now_ms()
        ));
        let _guard = TempDirGuard(dir.clone());
        let state = Arc::new(AppState::open_without_probe(dir).expect("open local state"));
        let snap = snapshot(&state);
        assert_eq!(snap["running"], false);
        assert_eq!(snap["mesh_connected"], false);
        assert_eq!(snap["transport_path"], "disconnected");
        assert!(snap["transport_rtt_ms"].is_null());
        assert_eq!(snap["transport_reconnects"], 0);
        assert_eq!(snap["fee_bps"], fees::FEE_BPS);

        let rendered = format_status(&snap);
        assert!(rendered.contains("Transport: path=disconnected  rtt=n/a  reconnects=0"));
    }
}
