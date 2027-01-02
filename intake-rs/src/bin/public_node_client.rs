#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use anyhow::{bail, Result};
use clap::Parser;
use lts_intake::{client, num, s};
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf, time::Duration};
#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:7420")]
    endpoint: String,
    #[arg(long)]
    handle: Option<String>,
    #[arg(long, default_value = "")]
    payout: String,
    #[arg(long,default_value="gemini",value_parser=["gemini","anthropic","openai"])]
    provider: String,
    #[arg(long, default_value = "")]
    model: String,
    #[arg(long, default_value_t = 1)]
    rounds: usize,
    #[arg(long)]
    info: bool,
    #[arg(long)]
    leaderboard: bool,
    #[arg(long)]
    dry: bool,
    #[arg(long, conflicts_with = "dry")]
    execute: bool,
}
fn run() -> Result<()> {
    let a = Args::parse();
    if a.dry || (!a.execute && !a.info && !a.leaderboard) {
        println!("Preview only: --execute is required to register, lease, call an LLM or submit.");
        return Ok(());
    }
    let c = client()?;
    let e = a.endpoint.trim_end_matches('/');
    if a.info || a.leaderboard {
        let v = lts_intake::get(
            &c,
            &format!("{e}/public/{}", if a.info { "info" } else { "leaderboard" }),
        )?;
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let handle = a
        .handle
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("--handle is required"))?;
    let p = PathBuf::from(env::var("HOME")?).join(".config/leftafewthingsout/public_node.json");
    let mut cfg: Value = fs::read_to_string(&p)
        .ok()
        .and_then(|x| serde_json::from_str(&x).ok())
        .unwrap_or(Value::Null);
    if s(&cfg, "endpoint") != e || s(&cfg, "handle") != handle || s(&cfg, "node_token").is_empty() {
        let r:Value=c.post(format!("{e}/public/register")).json(&json!({"handle":handle,"payout_address":a.payout,"llm_provider":format!("byo-{}",a.provider),"capabilities":["byo-llm","lean4-proof"]})).send()?.error_for_status()?.json()?;
        if r["ok"] != true {
            bail!("Registration failed: {r}")
        }
        cfg = json!({"endpoint":e,"handle":handle,"payout_address":a.payout,"node_id":r["node_id"],"node_token":r["node_token"]});
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut opts = fs::OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts.open(&p)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(serde_json::to_string_pretty(&cfg)?.as_bytes())?;
        println!("[REGISTERED] node_id={} handle={handle}", cfg["node_id"]);
    }
    for round in 1..=a.rounds {
        let lease: Value = c
            .post(format!("{e}/public/lease"))
            .bearer_auth(s(&cfg, "node_token"))
            .json(&json!({"node_id":cfg["node_id"],"ttl_sec":900}))
            .send()?
            .json()?;
        if lease["ok"] != true {
            println!("[ROUND {round}] No problem leased: {lease}");
            break;
        }
        let pid = s(&lease["problem"], "id");
        println!(
            "[ROUND {round}] Leased {pid} ({} liquid pts)",
            num(&lease["problem"], "liquid_points", 46)
        );
        let stmt = c
            .get(s(&lease, "statement_raw_url"))
            .send()?
            .error_for_status()?
            .text()?;
        let prompt=format!("You are proving a Lean 4.33.1 + Mathlib theorem for Left to Solve (`{pid}`).\nReturn ONLY a valid complete Lean 4 proof file in a ```lean ... ``` block with ZERO `sorry`, `admit`, `axiom`, or `native_decide`.\nPreserve the exact theorem name, namespace, and type signature.\n\nStatement file:\n```lean\n{stmt}\n```\n");
        let model = if a.model.is_empty() {
            match a.provider.as_str() {
                "gemini" => "gemini-2.5-pro",
                "anthropic" => "claude-sonnet-4-5",
                _ => "gpt-4.1",
            }
        } else {
            &a.model
        };
        let keyname = match a.provider.as_str() {
            "gemini" => "GEMINI_API_KEY",
            "anthropic" => "ANTHROPIC_API_KEY",
            _ => "OPENAI_API_KEY",
        };
        let key = env::var(keyname)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("Set {keyname} in your local shell"))?;
        let req=match a.provider.as_str(){"gemini"=>c.post(format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent")).query(&[("key",&key)]).json(&json!({"contents":[{"parts":[{"text":prompt}]}]})),"anthropic"=>c.post("https://api.anthropic.com/v1/messages").header("x-api-key",&key).header("anthropic-version","2023-06-01").json(&json!({"model":model,"max_tokens":4096,"messages":[{"role":"user","content":prompt}]})),_=>c.post(format!("{}/chat/completions",env::var("OPENAI_BASE_URL").unwrap_or("https://api.openai.com/v1".into()).trim_end_matches('/'))).bearer_auth(&key).json(&json!({"model":model,"messages":[{"role":"user","content":prompt}]}))};
        let resp = req
            .timeout(Duration::from_secs(120))
            .send()
            .map_err(|_| anyhow::anyhow!("LLM request failed"))?;
        if !resp.status().is_success() {
            bail!("LLM API HTTP {}", resp.status())
        }
        let v: Value = resp.json()?;
        let text = match a.provider.as_str() {
            "gemini" => s(&v["candidates"][0]["content"]["parts"][0], "text").to_owned(),
            "anthropic" => v["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|x| s(x, "type") == "text")
                .map(|x| s(x, "text"))
                .collect::<String>(),
            _ => s(&v["choices"][0]["message"], "content").to_owned(),
        };
        if text.trim().is_empty() {
            bail!("LLM response contained no proof text")
        }
        let code = text
            .split_once("```lean")
            .or_else(|| text.split_once("```"))
            .map(|(_, t)| t.split("```").next().unwrap_or(t))
            .unwrap_or(&text)
            .trim()
            .to_owned()
            + "\n";
        let r=c.post(format!("{e}/public/submit")).bearer_auth(s(&cfg,"node_token")).json(&json!({"node_id":cfg["node_id"],"problem_id":pid,"lean_code":code,"llm_model":format!("{}:{}",a.provider,if a.model.is_empty(){"default"}else{&a.model})})).send()?;
        let status = r.status();
        println!("[SUBMITTED] HTTP {status}: {}", r.text()?);
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}
fn main() {
    lts_intake::entry(run)
}
