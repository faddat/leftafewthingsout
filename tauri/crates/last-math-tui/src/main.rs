//! Explicit-action terminal frontend. Startup and snapshots never contact providers/hubs.
use last_math_core::{
    actions, catalog, compute, fees, llm, network,
    prover::{ContributionConfig, ScaleId},
    state::AppState,
};
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
};
use tokio::io::{AsyncBufReadExt, BufReader};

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
    accounts.iter().enumerate().map(|(i,a)|{
 let model=models.iter().find(|m|m["routes"].as_array().is_some_and(|rs|rs.iter().any(|r|r["providerId"].as_str()==Some(&a.provider_id)&&r["apiModelId"].as_str()==Some(&a.model)))).and_then(|m|m["name"].as_str()).unwrap_or("[custom model hidden]");
 json!({"account":i+1,"free_eligible":llm::free_eligible(a),"identity":"[redacted]","provider":catalog::provider_name(&a.provider_id).map(|s|terminal(&s)).unwrap_or_else(||"[custom provider hidden]".into()),"model":terminal(model),"enabled":a.enabled,"cooldown_until_ms":a.cooldown_until_ms,"tokens_used":a.tokens_used,"drafted":a.drafted_count,"verified":a.verified_count})}).collect()
}
fn snapshot(state: &Arc<AppState>) -> Value {
    let shared = actions::status_snapshot(state);
    let stats = shared.stats.as_ref().cloned().unwrap_or_default();
    let mesh = &shared.mesh;
    json!({"scope":"local process; no live network refresh","free_only":stats.config.as_ref().is_some_and(|cfg|cfg.free_only),"running":shared.running,"llm_lanes":stats.llm_lanes,"drafted":stats.llm_drafted,"verified":stats.llm_verified,"llm_tokens":stats.llm_tokens,"cpu_tested":stats.cpu_tested,"gpu_tested":stats.gpu_tested,"cpu_status":stats.cpu_status,"gpu_status":stats.gpu_status,"hits":stats.hits,"hits_reported":stats.hits_reported,"has_error":stats.last_error.is_some(),"mesh_online":mesh.online,"mesh_connected":mesh.connected,"accounts":account_rows(&shared.accounts),"catalog_models":catalog::model_count(),"fee_bps":fees::FEE_BPS,"hub_configured":state.hub_url().is_some()})
}
fn status(state: &Arc<AppState>) {
    let s = snapshot(state);
    if s["running"] == true {
        if s["free_only"] == true {
            if s["llm_lanes"] == 0 { println!("$0 drafting stopped. Check account or quota and restart."); }
            else { println!("$0 online inference via OpenRouter"); }
        }
        println!("CPU {} | GPU {}", s["cpu_status"], s["gpu_status"]);
    }
    println!("\nLOCAL STATUS  running={}  hub configured={}  mesh connected={}\nWork: CPU={} GPU={} | LLM lanes={} tokens={} drafts={} verified={}\nHits: {} (reported {}) | account count={} | error present={}\n",s["running"],s["hub_configured"],s["mesh_connected"],s["cpu_tested"],s["gpu_tested"],s["llm_lanes"],s["llm_tokens"],s["drafted"],s["verified"],s["hits"],s["hits_reported"],s["accounts"].as_array().map_or(0,Vec::len),s["has_error"]);
}
fn logs(state: &AppState, count: usize) {
    if let Some(c) = state.contribution() {
        let lines = c.log.snapshot();
        for (ts, line) in lines.iter().skip(lines.len().saturating_sub(count)) {
            let text = line.to_lowercase();
            let event = if text.contains("error") || text.contains("failed") {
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
            };
            println!("{ts}  {event}  [raw message withheld]");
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
    let words = line.split_whitespace().collect::<Vec<_>>();
    if words.is_empty() {
        return true;
    }
    match words.as_slice() {
        ["help"] => help(),
        ["status"] => status(state),
        ["join-public"] => {
            match network::begin_public_join(state) {
                Ok(attempt) => match network::join_public(state, attempt).await {
                    Ok(()) => println!("Joined the public network. Use refresh to read hub data."),
                    Err(message) => println!("{message}"),
                },
                Err(message) => println!("{message}"),
            }
        }
        ["register", handle] => {
            if state.hub_config().node_id.is_some() {
                println!("Already registered. Manage existing credentials on the Hub page.");
            } else if !state.mesh.status().connected {
                println!("Connect to the Iroh hub first.");
            } else {
                match network::register(state, handle, "").await {
                    Ok(_) => println!("Registered. The node credential was saved locally."),
                    Err(_) => println!("Registration failed. Check the handle and hub connection."),
                }
            }
        }
        ["smoke", index, flag @ ("--allow-spend" | "--free-only")] => {
            if state.contribution().is_some_and(|c| c.stats().running) {
                println!("Stop contribution before a smoke call.");
                return true;
            }
            let accounts = state.accounts.snapshot();
            let Some(account) = index.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|n| accounts.get(n)) else {
                println!("Choose an account number from accounts.");
                return true;
            };
            if !account.enabled || account.cooldown_until_ms > last_math_core::accounts::now_ms() {
                println!("Account is disabled or cooling down.");
                return true;
            }
            let free = *flag == "--free-only";
            if free && !llm::free_eligible(account) {
                println!("Choose a free-eligible OpenRouter account.");
                return true;
            }
            let Ok(credential) = state.accounts.credential(&account.id) else {
                println!("Account credential unavailable; use account-management UI.");
                return true;
            };
            let provider = catalog::provider_name(&account.provider_id).map(|s| terminal(&s)).unwrap_or_else(|| "[custom provider]".into());
            let result = if free {
                println!("Testing a free OpenRouter route.");
                llm::run_free_smoke(account, &credential).await
            } else {
                let Ok(route) = llm::resolve_route(&account.provider_id, &account.model, account.base_url.as_deref(), &credential, account.auth_method) else {
                    println!("Account route unavailable; check account configuration.");
                    return true;
                };
                println!("Smoke: {provider}; one call, {} output-token limit; charges may apply.", llm::SMOKE_OUTPUT_TOKENS);
                llm::run_llm_smoke(&route, true).await
            };
            match result {
                Ok(result) => println!("Smoke: provider={provider} status={} tokens={} elapsed_ms={}", if result.answered_ok { "ok" } else { "unexpected-or-truncated-answer" }, result.tokens_used, result.elapsed_ms),
                Err(error) => println!("Smoke failed: {}", terminal(&error)),
            }
        }
        ["smoke", ..] => {
            println!("Usage: smoke ACCOUNT --free-only|--allow-spend (one call; provider charges may apply).");
        }
        ["accounts"] => {
            for row in account_rows(&actions::status_snapshot(state).accounts) {
                println!("{row}")
            }
        }
        ["models"] => models(""),
        ["models", filter] => models(filter),
        ["fees"] => println!(
            "{}\nLocal contributor accounting only; no site transfer guaranteed.",
            serde_json::to_string(&fees::schedule()).unwrap_or_default()
        ),
        ["fees", points] => match points.parse::<f64>() {
            Ok(p) if p.is_finite() && p >= 0.0 => println!(
                "{}",
                serde_json::to_string(&fees::split(p, fees::FEE_BPS)).unwrap_or_default()
            ),
            _ => println!("Enter finite nonnegative points."),
        },
        ["logs"] => logs(state, 20),
        ["logs", count] => match count.parse::<usize>() {
            Ok(n) if n <= 400 => logs(state, n),
            _ => println!("Log count must be 0–400."),
        },
        ["refresh"] => {
            match network::refresh_hub(state,true).await {Ok(true)=>println!("Hub data refreshed."),Ok(false)=>println!("No refresh performed; check hub configuration."),Err(_)=>println!("Hub refresh failed; details withheld.")}
        }
        ["connect",path] | ["connect",path,"lafto"] | ["connect",path,"dumbpipe"] => {
            match private_invite(path) {
                Ok(invite)=> {let mode=words.get(2).copied().unwrap_or("lafto");match network::connect(state,&invite,mode,false).await{Ok(_)=>println!("Connection settings applied; use status to inspect local connection state."),Err(_)=>println!("Connection failed; invite, URL and error details withheld.")}},
                Err(())=>println!("Invite must be a nonempty UTF-8 private regular file (0600), at most 16 KiB, without symlink or multiple hard links. Supported on Linux/macOS.")
            }
        }
        ["stop"] => {
            actions::stop_contribution(state);
            println!("Stop requested for this process.");
        }
        ["quit"] | ["exit"] => return false,
        _ if words[0] == "start" => {
            if state.contribution().is_some_and(|c| c.stats().running) {
                println!("Already running; stop before changing modes.");
                return true;
            }
            let Some(mode) = words.get(1) else {
                println!("Usage: start cpu|gpu|llm|all [eco|turbo|big_way] [--free-only|--allow-spend]");
                return true;
            };
            let (mut run_cpu, mut run_gpu, mut run_llm) = (false, false, false);
            match *mode {
                "cpu" => run_cpu = true,
                "gpu" => run_gpu = true,
                "llm" => run_llm = true,
                "all" => {
                    run_cpu = true;
                    run_gpu = true;
                    run_llm = true
                }
                _ => {
                    println!("Unknown work mode.");
                    return true;
                }
            }
            let mut scale = ScaleId::Eco;
            let mut scale_seen = false;
            let mut spending = false;
            let mut free_only = false;
            for arg in &words[2..] {
                match *arg {
                    "--allow-spend" => spending = true,
                    "--free-only" => free_only = true,
                    "eco" | "turbo" | "big_way" if !scale_seen => {
                        scale = match *arg {
                            "eco" => ScaleId::Eco,
                            "turbo" => ScaleId::Turbo,
                            _ => ScaleId::BigWay,
                        };
                        scale_seen = true
                    }
                    _ => {
                        println!("Invalid start options.");
                        return true;
                    }
                }
            }
            if free_only && (spending || !run_llm) {
                println!("Use --free-only with llm or all, without --allow-spend.");
                return true;
            }
            if run_llm && !spending && !free_only {
                println!("Choose --free-only for free online inference via OpenRouter or --allow-spend to authorize charges.");
                return true;
            }
            if run_gpu {
                let state_copy=Arc::clone(state);
                if tokio::task::spawn_blocking(move||compute::initialize_gpu(&state_copy)).await.is_err() || !compute::gpu_probe(state).available {
                    println!("GPU initialization failed or unavailable; no work started. Choose cpu or llm explicitly to continue.");
                    return true;
                }
            }
            match actions::start_contribution(state,ContributionConfig{scale,free_only,run_llm,run_cpu,run_gpu}){Ok(())=>println!("Start requested. Use status or logs to inspect progress."),Err(_) if free_only=>println!("Free start rejected. Check cooldown or enable an OpenRouter API key with openrouter/free or a :free model and no URL override."),Err(_)=>println!("Start rejected by shared core. Check configured accounts, hub and selected mode; raw error withheld.")}
        }
        _ => println!("Unknown command. Type help; credentials are not accepted here."),
    };
    true
}
fn main() {
    let runtime = tokio::runtime::Runtime::new().expect("terminal runtime");
    let result = runtime.block_on(run());
    // A pending blocking stdin read can outlive Ctrl-C.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    if result.is_err() {
        std::process::exit(1)
    }
}
async fn run() -> Result<(), ()> {
    let mut snapshot_only = false;
    let mut data_dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("com.faddat.leftafewthingsout");
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            help();
            return Ok(());
        } else if arg == "--snapshot" {
            snapshot_only = true
        } else if arg == "--data-dir" {
            data_dir = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| eprintln!("--data-dir requires a path"))?;
        } else {
            eprintln!("Unknown option. Use --help.");
            return Err(());
        }
    }
    // MeshService construction is local; never call ensure_node, probe, or refresh here.
    let state = Arc::new(AppState::open_without_probe(data_dir).map_err(|error| {
        if error.starts_with("Cannot lock profile.") {
            eprintln!("{error}");
        } else {
            eprintln!("Unable to initialize local state. Check the profile directory and permissions.");
        }
    })?);
    if snapshot_only {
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
        tokio::select! {_ = tokio::signal::ctrl_c()=>break,line=input.next_line()=>match line{Ok(Some(line))=>{if line.len()>4096{println!("Command too long.");continue}if !dispatch(&state,&line).await{break}},Ok(None)=>break,Err(_)=>{eprintln!("Input closed.");break}}}
    }
    actions::stop_contribution(&state);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    tokio::task::spawn_blocking(move || drop(state))
        .await
        .map_err(|_| ())?;
    Ok(())
}
