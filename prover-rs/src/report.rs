use super::*;
use regex::Regex;
fn total(v: &V) -> f64 {
    v.as_object()
        .map(|o| o.values().filter_map(V::as_f64).sum())
        .unwrap_or(0.)
}
pub fn report(dir: &Path, as_json: bool) -> Result<()> {
    let mut rows = vec![];
    for d in entries(dir)? {
        let p = d.join("trials.jsonl");
        if !p.exists() {
            continue;
        }
        let cfg = if d.join("config.json").exists() {
            read(&d.join("config.json"))?
        } else {
            json!({})
        };
        let trials = lines(&p)?;
        if trials.is_empty() {
            continue;
        }
        let count = trials.len();
        let solved = trials
            .iter()
            .filter(|t| ["accepted", "receipted", "locally_verified"].contains(&s(t, "verdict")))
            .count();
        let bailed = trials
            .iter()
            .filter(|t| s(t, "verdict").starts_with("bailed"))
            .count();
        let sum = |k: &str| trials.iter().map(|t| n(t, k)).sum::<f64>();
        let pts = sum("liquid_points_earned");
        let tok = trials
            .iter()
            .map(|t| total(&t["usage"]) + total(&t["triage_usage"]))
            .sum::<f64>();
        let nc = trials
            .iter()
            .map(|t| {
                n(&t["usage"], "input_tokens")
                    + n(&t["usage"], "cache_write_tokens")
                    + n(&t["usage"], "output_tokens")
                    + n(&t["triage_usage"], "input_tokens")
                    + n(&t["triage_usage"], "cache_write_tokens")
                    + n(&t["triage_usage"], "output_tokens")
            })
            .sum::<f64>();
        let unpriced_trials = trials.iter().filter(|t| t["est_usd"].as_f64().is_none()).count();
        // Sum historical estimates as stored; do not reprice past usage.
        let usd = (unpriced_trials == 0).then(|| sum("est_usd"));
        let pts_per_usd = usd.filter(|cost| *cost > 0.).map(|cost| round(pts / cost, 2));
        let run_name = d
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        rows.push(json!({"run":run_name,"provider":cfg.get("provider").unwrap_or(&json!("?")),"model":cfg.get("model").unwrap_or(&json!("?")),"triage":cfg["triage_model"].as_str().unwrap_or("-"),"max_iters":cfg.get("max_iters").unwrap_or(&json!("-")),"token_cap":cfg.get("token_cap_per_problem").unwrap_or(&json!("-")),"n":count,"solved":solved,"solve_rate_pct":round(100.*solved as f64/count as f64,1),"bail_rate_pct":round(100.*bailed as f64/count as f64,1),"liquid_pts":pts as i64,"total_tokens":tok as i64,"non_cache_tokens":nc as i64,"pts_per_1m_tokens":round(ratio(pts,tok,1e6),2),"pts_per_1m_noncache":round(ratio(pts,nc,1e6),2),"est_usd":usd.map(|cost| round(cost,4)),"pts_per_usd":pts_per_usd,"unpriced_trials":unpriced_trials,"pts_per_hour":round(ratio(pts,sum("wall_seconds"),3600.),1)}));
    }
    rows.sort_by(|a, b| {
        n(b, "pts_per_1m_tokens")
            .total_cmp(&n(a, "pts_per_1m_tokens"))
            .then_with(|| b["est_usd"].is_number().cmp(&a["est_usd"].is_number()))
            .then_with(|| match (a["pts_per_usd"].as_f64(), b["pts_per_usd"].as_f64()) {
                (Some(a), Some(b)) => b.total_cmp(&a),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then(n(b, "liquid_pts").total_cmp(&n(a, "liquid_pts")))
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if rows.is_empty() {
        println!("No completed runs found in {}", dir.display());
    } else {
        println!(
            "{:34} {:10} {:20} {:7} {:5} {:10} {:8} {:7}",
            "RUN", "PROVIDER", "MODEL", "SOLVED", "PTS", "PTS/1M_TOK", "PTS/$1", "PTS/HR"
        );
        println!("{}", "-".repeat(110));
        for r in rows {
            let cost_efficiency = r["pts_per_usd"].as_f64()
                .map(|value| format!("{value:.2}"))
                .unwrap_or_else(|| "N/A".into());
            println!(
                "{:34.34} {:10.10} {:20.20} {:2}/{:<4} {:5} {:10.2} {:>8} {:7.1}",
                s(&r, "run"),
                s(&r, "provider"),
                s(&r, "model"),
                n(&r, "solved") as i64,
                n(&r, "n") as i64,
                n(&r, "liquid_pts") as i64,
                n(&r, "pts_per_1m_tokens"),
                cost_efficiency,
                n(&r, "pts_per_hour")
            );
        }
    }
    Ok(())
}
pub fn audit(manifest: &Path, oma: &Path, receipts: &Path, brain: &Path) -> Result<()> {
    let manifest = read(manifest)?;
    let (probs, _, _) = scorer::catalog(oma)?;
    let mut receipt_map = BTreeMap::new();
    if receipts.exists() {
        for line in fs::read_to_string(receipts)?.lines().skip(1) {
            let cols: Vec<_> = line.split('\t').collect();
            if cols.len() >= 8
                && cols[2] == "live"
                && ["receipt", "already_received", "identical_to_an_earlier_receipt"].contains(&cols[6])
            {
                if let Ok(seq) = cols[7].parse::<u64>() {
                    receipt_map.insert(seq, cols[4].to_owned());
                }
            }
        }
    }
    let submit = Regex::new(
        r"check_and_submit\.py\s+(proofs/[A-Za-z0-9_.'\-]+\.lean)|(?:check_and_submit|remote_check_and_submit)\s+(proofs/[A-Za-z0-9_.'\-]+\.lean)",
    )?;
    let seq_re = Regex::new(r#"(?:seq[=:\s]+|"seq"\s*:\s*)(\d{5,7})"#)?;
    let base = Regex::new(r"-c\d+$")?;
    let mut arms: BTreeMap<String, V> = BTreeMap::new();
    let mut global = BTreeMap::new();
    for w in manifest["workers"].as_array().unwrap_or(&vec![]) {
        let path = brain
            .join(s(w, "conversation_id"))
            .join(".system_generated/logs/transcript.jsonl");
        let mut input = 0.;
        let mut cache = 0.;
        let mut output = 0.;
        let mut turns = 0;
        let mut paths = BTreeSet::new();
        let mut seqs = BTreeSet::new();
        if path.exists() {
            for line in fs::read_to_string(&path)?.lines() {
                let Ok(ev) = serde_json::from_str::<V>(line) else {
                    continue;
                };
                if s(&ev, "type") == "PLANNER_RESPONSE" {
                    turns += 1;
                    input += n(&ev, "input_tokens");
                    cache += n(&ev, "cache_read_tokens");
                    output += n(&ev, "output_tokens");
                    for tc in ev["tool_calls"].as_array().unwrap_or(&vec![]) {
                        for c in submit.captures_iter(s(&tc["args"], "CommandLine")) {
                            if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                                paths.insert(m.as_str().to_owned());
                            }
                        }
                    }
                }
                let text = ev["content"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| ev["content"].to_string());
                if s(&ev, "type") != "SYSTEM_MESSAGE"
                    || text.contains("RECEIPT_CONFIRMED")
                    || text.contains("\"status\": \"receipt\"")
                    || text.contains("\"verdict\": \"accepted\"")
                {
                    for c in seq_re.captures_iter(&text) {
                        let seq = c[1].parse::<u64>()?;
                        if seq >= n(&manifest, "min_seq") as u64
                            && receipt_map.get(&seq).is_some_and(|p| paths.contains(p))
                        {
                            seqs.insert(seq);
                        }
                    }
                }
            }
        } else {
            eprintln!("missing {}", path.display());
        }
        let mut pts = 0.;
        let mut roots = 0;
        for seq in seqs {
            let Some(stem) = receipt_map
                .get(&seq)
                .and_then(|p| Path::new(p).file_stem())
            else {
                continue;
            };
            let pid = stem.to_string_lossy().into_owned();
            if pid.contains(".R") {
                continue;
            }
            let clean = base.replace(&pid, "");
            let p = probs.get(&pid).or_else(|| probs.get(clean.as_ref()));
            let worth = p.map(|p| n(p, "points")).filter(|x| *x > 0.).unwrap_or(
                if pid.starts_with("mo-") {
                    47.
                } else if pid.starts_with("oeis-") {
                    32.
                } else {
                    50.
                },
            );
            pts += worth;
            roots += 1;
            global.insert(seq, (pid, worth));
        }
        let a=arms.entry(s(w,"arm").into()).or_insert_with(||json!({"arm":w["arm"],"model":w["model"],"workers":0,"turns":0,"total_tokens":0,"non_cache_tokens":0,"output_tokens":0,"root_proofs":0,"liquid_points":0}));
        for (k, v) in [
            ("workers", 1.),
            ("turns", turns as f64),
            ("total_tokens", input + cache + output),
            ("non_cache_tokens", input + output),
            ("output_tokens", output),
            ("root_proofs", roots as f64),
            ("liquid_points", pts),
        ] {
            a[k] = json!(n(a, k) + v);
        }
    }
    println!(
        "{:28} {:24} {:5} {:7} {:12} {:10} {:10}",
        "ARM", "MODEL", "ROOTS", "LIQ_PTS", "NONCACHE_TOK", "PTS/1M_NC", "PTS/1M_ALL"
    );
    println!("{}", "-".repeat(102));
    let mut rows: Vec<_> = arms.values().collect();
    rows.sort_by(|a, b| {
        ratio(n(b, "liquid_points"), n(b, "non_cache_tokens"), 1.).total_cmp(&ratio(
            n(a, "liquid_points"),
            n(a, "non_cache_tokens"),
            1.,
        ))
    });
    for a in &rows {
        println!(
            "{:28} {:24.24} {:5} {:7} {:12} {:10.2} {:10.2}",
            s(a, "arm"),
            s(a, "model"),
            n(a, "root_proofs") as i64,
            n(a, "liquid_points") as i64,
            n(a, "non_cache_tokens") as i64,
            ratio(n(a, "liquid_points"), n(a, "non_cache_tokens"), 1e6),
            ratio(n(a, "liquid_points"), n(a, "total_tokens"), 1e6)
        );
    }
    let nc: f64 = rows.iter().map(|a| n(a, "non_cache_tokens")).sum();
    let total: f64 = rows.iter().map(|a| n(a, "total_tokens")).sum();
    let pts: f64 = global.values().map(|x| x.1).sum();
    println!("{}", "-".repeat(102));
    println!(
        "{:28} {:24} {:5} {:7} {:12} {:10.2} {:10.2}",
        "ALL ARMS (deduped)",
        "",
        global.len(),
        pts as i64,
        nc as i64,
        ratio(pts, nc, 1e6),
        ratio(pts, total, 1e6)
    );
    let dupes = rows
        .iter()
        .map(|a| n(a, "root_proofs") as usize)
        .sum::<usize>()
        - global.len();
    if dupes > 0 {
        println!(
            "Note: {dupes} cross-arm duplicate root receipt(s) removed from the combined total."
        );
    }
    Ok(())
}
