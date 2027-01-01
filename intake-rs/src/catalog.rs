use anyhow::{Context, Result};
use serde_json::{json, Value as V};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};
fn s<'a>(v: &'a V, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn n(v: &V, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.)
}
fn num(v: &V, k: &str, d: f64) -> f64 {
    v[k].as_f64().unwrap_or(d)
}
fn read(p: &Path) -> Result<V> {
    let mut s = String::new();
    if p.extension().is_some_and(|x| x == "gz") {
        flate2::read::GzDecoder::new(fs::File::open(p)?).read_to_string(&mut s)?;
    } else {
        s = fs::read_to_string(p)?;
    }
    serde_json::from_str(&s).with_context(|| format!("reading {}", p.display()))
}
fn entries(p: &Path) -> Result<Vec<PathBuf>> {
    if !p.exists() {
        return Ok(vec![]);
    }
    let mut a = fs::read_dir(p)?
        .map(|x| x.map(|x| x.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    a.sort();
    Ok(a)
}
use regex::Regex;
fn keys(v: &V) -> BTreeSet<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}
fn tracked(dir: &Path, sub: &str) -> Result<BTreeSet<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-tree", "-r", "--name-only", "HEAD", sub])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git ls-tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|x| {
            Path::new(x)
                .file_name()?
                .to_str()?
                .strip_suffix(".lean")
                .map(str::to_owned)
        })
        .collect())
}
fn utility(p: &V, c: &V) -> f64 {
    let id = s(p, "id");
    if let Some(u) = c[id].as_f64() {
        return u.round_ties_even().clamp(0., 100.);
    }
    let variant = Regex::new(r"\.variants?\.").unwrap();
    if let Some(m) = variant.find(id) {
        if let Some(u) = c[&id[..m.start()]].as_f64() {
            return (u - 20.).max(10.).round_ties_even().clamp(0., 100.);
        }
    }
    let mut u = num(p, "fame", 40.);
    if !p["prize"].is_null() && p["prize"] != json!("") {
        u += 10.;
    }
    if n(p, "forumPosts") > 0. {
        u += (2. * (1. + n(p, "forumPosts")).log2()).min(10.);
    }
    if variant.is_match(id) {
        u = (u - 15.).max(10.);
    }
    u.round_ties_even().clamp(0., 100.)
}
fn fame(p: &V) -> f64 {
    if p["_has_explicit_fame"] == true && p["fame"].is_number() {
        return n(p, "fame").round_ties_even().clamp(1., 100.);
    }
    let mut f: f64 = match s(p, "source") {
        "Millennium Prize" => 100.,
        "Related to the Millennium Prize problems" => 90.,
        "Hilbert's Problems" => 95.,
        "Wikipedia" => 85.,
        "Green's 100 Open Problems" => 78.,
        "Kourovka Notebook" => 60.,
        "MathOverflow" => 58.,
        "Erdős Problems" => 62.,
        "OEIS" => 42.,
        "Wikipedia list (not formalized)" => 80.,
        "Open Problem Garden" => 45.,
        "Erdős Problems (not formalized)" => 58.,
        _ => 50.,
    };
    let prize = s(p, "prize").replace(',', "");
    if let Some(c) = Regex::new(r"[$£](\d+)").unwrap().captures(&prize) {
        f += (4. * (1. + c[1].parse::<f64>().unwrap_or(0.)).log10()).min(18.);
    }
    f += 8. * n(p, "stars");
    f.round_ties_even().clamp(1., 100.)
}
pub fn catalog(dir: &Path) -> Result<(BTreeMap<String, V>, V, BTreeMap<String, String>)> {
    let data = dir.join("data");
    let curated = read(&data.join("utility.json"))?;
    let raw = read(&data.join("twins.json"))?;
    let mut twins = BTreeMap::new();
    let mut pair = |a: &str, b: &str| {
        twins.insert(a.into(), b.into());
        twins.insert(b.into(), a.into());
    };
    if let Some(a) = raw.as_array() {
        for row in a {
            if let Some(r) = row.as_array() {
                if r.len() == 2 {
                    if let (Some(a), Some(b)) = (r[0].as_str(), r[1].as_str()) {
                        pair(a, b)
                    }
                }
            }
        }
    } else if let Some(o) = raw.as_object() {
        for (a, b) in o {
            if let Some(b) = b.as_str() {
                pair(a, b)
            }
        }
    }
    let statements = read(&data.join("statements.json"))?;
    let tracked_stmts = tracked(dir, "statements")?;
    let mut settled = BTreeSet::new();
    let mut confirmed = BTreeSet::new();
    let p = dir.join("content/open_review.json");
    if p.exists() {
        let v = read(&p)?;
        settled.extend(keys(&v["known"]));
        confirmed = keys(&v["confirmed"]);
    }
    let p = dir.join("content/community_review.json");
    if p.exists() {
        settled.extend(keys(&read(&p)?["known"]).difference(&confirmed).cloned());
    }
    let mut paths = entries(&data.join("settled_elsewhere"))?;
    paths.push(data.join("settled_elsewhere.json"));
    for p in paths {
        if p.exists() && p.extension().is_some_and(|x| x == "json") {
            settled.extend(keys(&read(&p)?["entries"]));
        }
    }
    let p = data.join("status_overrides.json");
    if p.exists() {
        for e in read(&p)?["entries"].as_array().unwrap_or(&vec![]) {
            if s(e, "status") == "solved" {
                settled.insert(s(e, "id").into());
            }
        }
    }
    let mut probs = BTreeMap::new();
    let mut register = |mut p: V| {
        let id = s(&p, "id").to_owned();
        if probs.contains_key(&id) {
            return;
        }
        let has = statements.get(&id).is_some() || tracked_stmts.contains(&id);
        if s(&p, "kind") == "unformalized" && has {
            p["kind"] = json!("open");
            p["formalizedHere"] = json!(true);
        }
        if s(&p, "kind") == "open" && settled.contains(&id) {
            p["kind"] = json!("known");
        }
        p["fame"] = json!(fame(&p));
        let u = utility(&p, &curated);
        p["utility"] = json!(u as i64);
        let d = num(&p, "difficulty", 50.).clamp(0., 100.);
        let base = ((0.65 * d.powf(1.5) + 0.35 * u.powf(1.5)) / 10.) * (0.75 + 0.5 * u / 100.);
        let pts = base.round_ties_even().max(1.);
        p["points"] = json!(if s(&p, "kind") == "unformalized" {
            0
        } else if s(&p, "kind") == "open" {
            (pts * 1.5).round_ties_even() as i64
        } else {
            pts as i64
        });
        p["has_statement_file"] = json!(has);
        probs.insert(id, p);
    };
    let clay = [
        "PoincareConjecture.poincare_conjecture",
        "ComplexityTheory.P_ne_NP",
        "NavierStokes.navier_stokes_existence_and_smoothness_R3",
        "NavierStokes.navier_stokes_existence_and_smoothness_periodic",
        "RiemannHypothesis.riemann_hypothesis",
        "YangMills.yang_mills",
        "HodgeConjecture.hodge_conjecture",
        "WeierstrassCurve.Affine.Rat.weakBSD",
        "WeierstrassCurve.Affine.Rat.strongBSD",
    ];
    for raw in read(&data.join("catalog.json"))?["problems"]
        .as_array()
        .unwrap_or(&vec![])
    {
        let mut p = raw.clone();
        if s(&p, "source") == "Millennium Prize" && !clay.contains(&s(&p, "id")) {
            p["source"] = json!("Related to the Millennium Prize problems");
        }
        if ["ComplexityTheory.coP_eq_P", "ComplexityTheory.P_subset_BPP"].contains(&s(&p, "id")) {
            p["difficulty"] = json!(num(&p, "difficulty", 6.).min(6.));
        } else if s(&p, "kind") == "warmup" && s(&p, "category") == "textbook" {
            p["kind"] = json!("known");
            p["difficulty"] = json!((if n(&p, "difficulty") == 0. {
                16.
            } else {
                n(&p, "difficulty")
            } + 26.)
                .min(100.));
        }
        if s(&p, "kind") == "open"
            && Regex::new(r"^(proved|disproved|solved)\b")
                .unwrap()
                .is_match(s(&p, "erdosState"))
            && !Regex::new(r"\.variants?\.").unwrap().is_match(s(&p, "id"))
        {
            p["kind"] = json!("known");
        }
        register(p);
    }
    for p in read(&data.join("extra.json"))?["problems"]
        .as_array()
        .unwrap_or(&vec![])
    {
        register(p.clone());
    }
    let e = read(&data.join("extra2.json"))?;
    for r in e["rows"].as_array().unwrap_or(&vec![]) {
        register(
            json!({"id":r[0],"title":r[1],"source":e["sources"].get(r[2].as_u64().unwrap_or(0) as usize).cloned().unwrap_or(json!("extra2")),"kind":"unformalized","difficulty":r.get(8).unwrap_or(&json!(50)),"fame":r.get(7).unwrap_or(&json!(40)),"_has_explicit_fame":true,"forumPosts":r.get(11).unwrap_or(&json!(0)),"prize":null}),
        );
    }
    for r in read(&data.join("extra3.json.gz"))?["rows"]
        .as_array()
        .unwrap_or(&vec![])
    {
        let score = r[4].as_i64().unwrap_or(0);
        let q = r[0]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| r[0].to_string());
        register(
            json!({"id":format!("mo-{q}"),"title":r[1],"source":"MathOverflow (not formalized)","kind":"unformalized","difficulty":55+15.min(score.div_euclid(20)),"fame":33+35.min(score.div_euclid(4)),"_has_explicit_fame":true,"forumPosts":r.get(6).unwrap_or(&json!(0)),"prize":null}),
        );
    }
    Ok((probs, curated, twins))
}
