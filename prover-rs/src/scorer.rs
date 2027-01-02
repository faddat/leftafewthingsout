use super::*;
use regex::Regex;
use std::sync::LazyLock;

// These patterns are invariant across the corpus; compiling per problem dominates scoring.
static VARIANT: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\.variants?\.").ok());
static PRIZE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[$£](\d+)").ok());
static SETTLED_STATE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(proved|disproved|solved)\b").ok());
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
    if let Some(variant) = VARIANT.as_ref() {
        if let Some(m) = variant.find(id) {
            if let Some(u) = c[&id[..m.start()]].as_f64() {
                return (u - 20.).max(10.).round_ties_even().clamp(0., 100.);
            }
        }
    }
    let mut u = num(p, "fame", 40.);
    if !p["prize"].is_null() && p["prize"] != json!("") {
        u += 10.;
    }
    if n(p, "forumPosts") > 0. {
        u += (2. * (1. + n(p, "forumPosts")).log2()).min(10.);
    }
    if VARIANT.as_ref().is_some_and(|re| re.is_match(id)) {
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
    if let Some(c) = PRIZE.as_ref().and_then(|re| re.captures(&prize)) {
        f += (4. * (1. + c[1].parse::<f64>().unwrap_or(0.)).log10()).min(18.);
    }
    f += 8. * n(p, "stars");
    f.round_ties_even().clamp(1., 100.)
}
pub type CatalogData = (BTreeMap<String, V>, V, BTreeMap<String, String>);

pub fn catalog(dir: &Path) -> Result<CatalogData> {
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
            && SETTLED_STATE
                .as_ref()
                .is_some_and(|re| re.is_match(s(&p, "erdosState")))
            && !VARIANT.as_ref().is_some_and(|re| re.is_match(s(&p, "id")))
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
fn bucket(id: &str, kind: &str) -> &'static str {
    if kind == "known" {
        "known_result"
    } else if id.starts_with("oeis-") || id.starts_with("Oeis") {
        "oeis"
    } else if id.starts_with("mo-") {
        "mathoverflow"
    } else if id.starts_with("mse-") {
        "mse"
    } else if id.starts_with("arxiv-") {
        "arxiv"
    } else if ["opg-", "wp-", "wpc-"].iter().any(|p| id.starts_with(p)) {
        "opg_wp"
    } else if id.starts_with("Erdos") {
        "erdos"
    } else {
        "other"
    }
}
fn cmp(a: &V, b: &V, fields: &[(&str, bool)]) -> std::cmp::Ordering {
    for (k, desc) in fields {
        let ord = n(a, k).total_cmp(&n(b, k));
        if !ord.is_eq() {
            return if *desc { ord.reverse() } else { ord };
        }
    }
    s(a, "id").cmp(s(b, "id"))
}
pub fn build(dir: &Path, receipts: &Path, out: &Path) -> Result<V> {
    let (probs, _, twins) = catalog(dir)?;
    let mut solved = tracked(dir, "proofs")?;
    if receipts.exists() {
        for l in fs::read_to_string(receipts)?.lines() {
            if let Some(p) = l.split('\t').nth(4) {
                if let Some(p) = p
                    .strip_prefix("proofs/")
                    .and_then(|x| x.strip_suffix(".lean"))
                {
                    solved.insert(p.into());
                }
            }
        }
    }
    let is_solved =
        |id: &str| solved.contains(id) || twins.get(id).is_some_and(|t| solved.contains(t));
    let mut roots = vec![];
    for (id, p) in &probs {
        if s(p, "kind") == "unformalized"
            || is_solved(id)
            || ["Erdos128", "erdos_128", "Erdos697", "erdos_697"]
                .iter()
                .any(|x| id.contains(x))
            || n(p, "points") <= 0.
        {
            continue;
        }
        let size = fs::metadata(dir.join("statements").join(format!("{id}.lean")))
            .map(|m| m.len())
            .unwrap_or(0);
        let d = num(p, "difficulty", 50.);
        let ev = round(
            n(p, "points") / d.max(15.) * if s(p, "kind") == "known" { 1.25 } else { 1. }
                / (1. + if size > 0 { size as f64 / 6000. } else { 0.5 }),
            4,
        );
        roots.push(json!({"id":id,"repo_path":format!("proofs/{id}.lean"),"target_type":"root","liquid_points":p["points"],"difficulty":d as i64,"utility":p["utility"],"kind":p["kind"],"bucket":bucket(id,s(p,"kind")),"source":s(p,"source"),"statement_bytes":size,"ev_score":ev}));
    }
    roots.sort_by(|a, b| {
        cmp(
            a,
            b,
            &[
                ("ev_score", true),
                ("liquid_points", true),
                ("difficulty", false),
            ],
        )
    });
    let mut closures = vec![];
    let red = Regex::new(r"^(.+)\.R(\d+)$")?;
    let hyp = Regex::new(r"(?:def|abbrev)\s+(H\d+)\b")?;
    for file in entries(&dir.join("reductions"))? {
        if file.extension().is_none_or(|x| x != "lean") {
            continue;
        }
        let Some(stem) = file.file_stem() else {
            continue;
        };
        let name = stem.to_string_lossy();
        let Some(c) = red.captures(&name) else {
            continue;
        };
        let id = &c[1];
        let Some(p) = probs.get(id) else { continue };
        if c[2].parse::<u32>()? > 3
            || is_solved(id)
            || id.contains("Erdos128")
            || id.contains("erdos_128")
            || s(p, "kind") == "unformalized"
        {
            continue;
        }
        let txt = fs::read_to_string(&file)?;
        let hs: BTreeSet<_> = hyp.captures_iter(&txt).map(|c| c[1].to_owned()).collect();
        if hs.len() < 2 {
            continue;
        }
        let unsolved: Vec<_> = hs
            .iter()
            .map(|h| format!("{name}.{h}"))
            .filter(|x| !solved.contains(x))
            .collect();
        if unsolved.len() != 1 {
            continue;
        }
        let leaf = &unsolved[0];
        closures.push(json!({"id":leaf,"repo_path":format!("proofs/{leaf}.lean"),"target_type":"tree_close_root","root_id":id,"liquid_points":(n(p,"points") as usize/hs.len()).max(1),"root_points_unlocked":p["points"],"difficulty":num(p,"difficulty",50.) as i64,"utility":p["utility"],"kind":p["kind"],"bucket":bucket(id,s(p,"kind")),"source":s(p,"source"),"statement_bytes":file.metadata()?.len(),"ev_score":round(n(p,"points")/num(p,"difficulty",50.).max(15.),4)}));
    }
    closures.sort_by(|a, b| {
        cmp(
            a,
            b,
            &[("root_points_unlocked", true), ("difficulty", false)],
        )
    });
    let mut bench = vec![];
    let mut used = BTreeSet::new();
    for (b, q) in [
        ("oeis", 20),
        ("mathoverflow", 15),
        ("mse", 8),
        ("arxiv", 7),
        ("known_result", 10),
    ] {
        let mut pool: Vec<_> = roots
            .iter()
            .filter(|r| {
                s(r, "bucket") == b
                    && n(r, "statement_bytes") > 0.
                    && n(r, "statement_bytes") <= 8000.
            })
            .cloned()
            .collect();
        pool.sort_by(|a, b| {
            n(a, "difficulty")
                .total_cmp(&n(b, "difficulty"))
                .then(n(b, "liquid_points").total_cmp(&n(a, "liquid_points")))
                .then(hash(s(a, "id"))[..8].cmp(&hash(s(b, "id"))[..8]))
        });
        for r in pool.into_iter().take(q) {
            used.insert(s(&r, "id").to_owned());
            bench.push(r);
        }
    }
    if bench.len() < 60 {
        for r in &roots {
            if !used.contains(s(r, "id"))
                && s(r, "bucket") == "known_result"
                && n(r, "difficulty") <= 45.
            {
                bench.push(r.clone());
                used.insert(s(r, "id").into());
                if bench.len() >= 60 {
                    break;
                }
            }
        }
    }
    let mut a: Vec<_> = roots
        .iter()
        .filter(|r| {
            ["mathoverflow", "mse", "arxiv"].contains(&s(r, "bucket"))
                && n(r, "statement_bytes") > 0.
                && n(r, "statement_bytes") <= 5000.
                && n(r, "liquid_points") >= 25.
        })
        .cloned()
        .collect();
    let mut b: Vec<_> = roots
        .iter()
        .filter(|r| {
            s(r, "bucket") == "oeis"
                && n(r, "statement_bytes") > 0.
                && n(r, "statement_bytes") <= 4000.
                && n(r, "liquid_points") >= 20.
        })
        .cloned()
        .collect();
    let c: Vec<_> = roots
        .iter()
        .filter(|r| s(r, "bucket") == "known_result" && n(r, "difficulty") <= 50.)
        .cloned()
        .collect();
    for rows in [&mut a, &mut b] {
        rows.sort_by(|a, b| cmp(a, b, &[("statement_bytes", false), ("liquid_points", true)]));
    }
    fs::create_dir_all(out.join("benchmarks"))?;
    fs::create_dir_all(out.join("queues"))?;
    write_lines(&out.join("benchmarks/stratified_v1.jsonl"), &bench)?;
    for (name, rows) in [
        ("live_liquid_roots", &roots),
        ("live_tree_closures", &closures),
        ("tier_a_mo_mse_arxiv_roots", &a),
        ("tier_b_oeis_compact_roots", &b),
        ("tier_c_known_results_roots", &c),
    ] {
        write_lines(&out.join(format!("queues/{name}.jsonl")), rows)?;
    }
    let sum = |rows: &[V]| rows.iter().map(|r| n(r, "liquid_points")).sum::<f64>();
    let summary = json!({"total_catalog_problems":probs.len(),"solved_known_count":solved.len(),"open_liquid_roots":roots.len(),"tier_a_mo_mse_arxiv_compact":a.len(),"tier_b_oeis_compact":b.len(),"tier_c_known_d_le_50":c.len(),"one_leaf_root_closures":closures.len(),"benchmark_v1_count":bench.len(),"benchmark_v1_total_liquid_points":sum(&bench) as i64,"avg_liquid_points_roots":round(sum(&roots)/roots.len().max(1) as f64,2)});
    fs::write(
        out.join("queues/summary.json"),
        serde_json::to_string_pretty(&summary)?,
    )?;
    Ok(summary)
}

#[cfg(test)]
mod scorer_cache_tests {
    use super::*;
    fn reference_utility(p: &V, c: &V) -> f64 {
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
    fn reference_fame(p: &V) -> f64 {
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

    fn corpus() -> Vec<V> {
        vec![
            json!({"id":"Exercise.root","source":"OEIS","forumPosts":0}),
            json!({"id":"Exercise.root.variant.one","source":"Wikipedia","prize":"$1,000","stars":1,"forumPosts":7}),
            json!({"id":"Exercise.root.variants.two","source":"Erdős Problems","prize":"£250","stars":0,"forumPosts":1}),
            json!({"id":"Exercise.variantish.one","source":"MathOverflow","prize":"none","fame":37.5,"_has_explicit_fame":true}),
            json!({"id":"Exercise.variants.three.variant.four","source":"unknown","prize":"$٣٠","fame":99,"forumPosts":100}),
            json!({"id":"Exercise.variant.end","source":"Millennium Prize","prize":null,"stars":5}),
        ]
    }
    #[test]
    fn scoring_matches_original_for_curated_variants_prizes_and_fallbacks() {
        let curated = json!({"Exercise.root":67.5,"Exercise.variant.end":103,"Exercise":23.5});
        for mut row in corpus() {
            assert_eq!(fame(&row), reference_fame(&row));
            row["fame"] = json!(fame(&row));
            assert_eq!(utility(&row, &curated), reference_utility(&row, &curated));
            assert_eq!(
                utility(&row, &json!({})),
                reference_utility(&row, &json!({}))
            );
        }
        assert_eq!(
            utility(&json!({"id":"Exercise.root.variant.one"}), &curated),
            48.
        );
        let settled_re = Regex::new(r"^(proved|disproved|solved)\b").unwrap();
        for text in [
            "proved",
            "disproved yesterday",
            "solved!",
            "solvedness",
            "PROVED",
            "solved_thing",
            "solvedé",
        ] {
            assert_eq!(
                SETTLED_STATE.as_ref().is_some_and(|re| re.is_match(text)),
                settled_re.is_match(text)
            );
        }
    }

    #[test]
    fn bucket_classification_and_cmp_ordering_work_as_expected() {
        assert_eq!(bucket("oeis-a000045", "known"), "known_result");
        assert_eq!(bucket("oeis-a000045", "open"), "oeis");
        assert_eq!(bucket("OeisA123", "open"), "oeis");
        assert_eq!(bucket("mo-999", "open"), "mathoverflow");
        assert_eq!(bucket("mse-42", "open"), "mse");
        assert_eq!(bucket("arxiv-2401.00001", "open"), "arxiv");
        assert_eq!(bucket("opg-12", "open"), "opg_wp");
        assert_eq!(bucket("wp-foo", "open"), "opg_wp");
        assert_eq!(bucket("wpc-bar", "open"), "opg_wp");
        assert_eq!(bucket("Erdos100", "open"), "erdos");
        assert_eq!(bucket("CustomProblem", "open"), "other");

        let a = json!({"id": "b", "ev_score": 2.5, "liquid_points": 30, "difficulty": 40});
        let b = json!({"id": "a", "ev_score": 2.5, "liquid_points": 30, "difficulty": 40});
        let c = json!({"id": "c", "ev_score": 3.0, "liquid_points": 10, "difficulty": 80});
        let mut rows = [a.clone(), b.clone(), c.clone()];
        rows.sort_by(|x, y| {
            cmp(
                x,
                y,
                &[
                    ("ev_score", true),
                    ("liquid_points", true),
                    ("difficulty", false),
                ],
            )
        });
        assert_eq!(s(&rows[0], "id"), "c");
        assert_eq!(s(&rows[1], "id"), "a");
        assert_eq!(s(&rows[2], "id"), "b");
    }

    #[test]
    fn fame_and_utility_clamping_edge_cases() {
        let low_explicit = json!({"id": "low", "fame": -50, "_has_explicit_fame": true});
        assert_eq!(fame(&low_explicit), 1.);

        let high_explicit = json!({"id": "high", "fame": 250, "_has_explicit_fame": true});
        assert_eq!(fame(&high_explicit), 100.);

        let variant_floor = json!({"id": "Tiny.variant.1", "fame": 12});
        assert_eq!(utility(&variant_floor, &json!({"Tiny": 15})), 10.);
        assert_eq!(utility(&variant_floor, &json!({})), 10.);
    }
    #[test]
    #[ignore = "local scoring microbenchmark; no repository or network access"]
    fn time_cached_and_original_scoring() {
        use std::{hint::black_box, time::Instant};
        let rows = corpus();
        let curated = json!({"Exercise.root":67.5});
        let rounds = 500;
        let start = Instant::now();
        let mut before = 0.;
        for _ in 0..rounds {
            for row in &rows {
                before += black_box(reference_fame(black_box(row)))
                    + black_box(reference_utility(black_box(row), &curated));
            }
        }
        let original = start.elapsed();
        let start = Instant::now();
        let mut after = 0.;
        for _ in 0..rounds {
            for row in &rows {
                after +=
                    black_box(fame(black_box(row))) + black_box(utility(black_box(row), &curated));
            }
        }
        let cached = start.elapsed();
        assert_eq!(before, after);
        println!(
            "scorer {} rows: original={:?}, cached={:?}, speedup={:.2}x",
            rounds * rows.len(),
            original,
            cached,
            original.as_secs_f64() / cached.as_secs_f64()
        );
    }
}
