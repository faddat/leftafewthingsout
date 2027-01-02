use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{json, Value as V};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};
fn cached_regex(
    slot: &'static OnceLock<std::result::Result<Regex, String>>,
    pat: &str,
) -> Result<&'static Regex> {
    match slot.get_or_init(|| Regex::new(pat).map_err(|e| e.to_string())) {
        Ok(re) => Ok(re),
        Err(e) => Err(anyhow::anyhow!("invalid regex `{pat}`: {e}")),
    }
}
fn variant_regex() -> Result<&'static Regex> {
    static RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    cached_regex(&RE, r"\.variants?\.")
}
fn prize_regex() -> Result<&'static Regex> {
    static RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    cached_regex(&RE, r"[$£](\d+)")
}
fn erdos_settled_regex() -> Result<&'static Regex> {
    static RE: OnceLock<std::result::Result<Regex, String>> = OnceLock::new();
    cached_regex(&RE, r"^(proved|disproved|solved)\b")
}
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
fn utility(p: &V, c: &V) -> Result<f64> {
    let id = s(p, "id");
    if let Some(u) = c[id].as_f64() {
        return Ok(u.round_ties_even().clamp(0., 100.));
    }
    let variant = variant_regex()?;
    if let Some(m) = variant.find(id) {
        if let Some(u) = c[&id[..m.start()]].as_f64() {
            return Ok((u - 20.).max(10.).round_ties_even().clamp(0., 100.));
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
    Ok(u.round_ties_even().clamp(0., 100.))
}
fn fame(p: &V) -> Result<f64> {
    if p["_has_explicit_fame"] == true && p["fame"].is_number() {
        return Ok(n(p, "fame").round_ties_even().clamp(1., 100.));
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
    if let Some(c) = prize_regex()?.captures(&prize) {
        f += (4. * (1. + c[1].parse::<f64>().unwrap_or(0.)).log10()).min(18.);
    }
    f += 8. * n(p, "stars");
    Ok(f.round_ties_even().clamp(1., 100.))
}
pub type CatalogBundle = (BTreeMap<String, V>, V, BTreeMap<String, String>);

pub fn catalog(dir: &Path) -> Result<CatalogBundle> {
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
    let mut register = |mut p: V| -> Result<()> {
        let id = s(&p, "id").to_owned();
        if id.is_empty() || probs.contains_key(&id) {
            return Ok(());
        }
        let has = statements.get(&id).is_some() || tracked_stmts.contains(&id);
        if s(&p, "kind") == "unformalized" && has {
            p["kind"] = json!("open");
            p["formalizedHere"] = json!(true);
        }
        if s(&p, "kind") == "open" && settled.contains(&id) {
            p["kind"] = json!("known");
        }
        p["fame"] = json!(fame(&p)?);
        let u = utility(&p, &curated)?;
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
        Ok(())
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
    let erdos_re = erdos_settled_regex()?;
    let var_re = variant_regex()?;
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
            && erdos_re.is_match(s(&p, "erdosState"))
            && !var_re.is_match(s(&p, "id"))
        {
            p["kind"] = json!("known");
        }
        register(p)?;
    }
    for p in read(&data.join("extra.json"))?["problems"]
        .as_array()
        .unwrap_or(&vec![])
    {
        register(p.clone())?;
    }
    let e = read(&data.join("extra2.json"))?;
    for r in e["rows"].as_array().unwrap_or(&vec![]) {
        register(
            json!({"id":r[0],"title":r[1],"source":e["sources"].get(r[2].as_u64().unwrap_or(0) as usize).cloned().unwrap_or(json!("extra2")),"kind":"unformalized","difficulty":r.get(8).unwrap_or(&json!(50)),"fame":r.get(7).unwrap_or(&json!(40)),"_has_explicit_fame":true,"forumPosts":r.get(11).unwrap_or(&json!(0)),"prize":null}),
        )?;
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
        )?;
    }
    Ok((probs, curated, twins))
}

/// Validation and deduplication report for a model catalog (`aaCatalog.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCatalogReport {
    /// Deduplicated valid model entries (first valid occurrence wins).
    pub deduplicated_models: Vec<V>,
    /// Slugs that appeared more than once in `models` (sorted, unique).
    pub duplicate_slugs: Vec<String>,
    /// Schema validation issues detected across the catalog and its entries.
    pub issues: Vec<String>,
    /// All unique valid model slugs found in `models`.
    pub valid_slugs: BTreeSet<String>,
    /// Unique valid model slugs that declare at least one valid route.
    pub routable_slugs: BTreeSet<String>,
}

impl ModelCatalogReport {
    pub fn is_valid(&self) -> bool {
        self.duplicate_slugs.is_empty() && self.issues.is_empty()
    }

    pub fn to_json(&self) -> V {
        json!({
            "valid": self.is_valid(),
            "deduplicated_count": self.deduplicated_models.len(),
            "valid_slug_count": self.valid_slugs.len(),
            "routable_slug_count": self.routable_slugs.len(),
            "duplicate_slugs": self.duplicate_slugs,
            "issues": self.issues,
        })
    }
}

fn valid_slug(slug: &str) -> bool {
    crate::valid(slug)
}

fn check_optional_non_negative_num(
    entry: &V,
    key: &str,
    ctx: &str,
    issues: &mut Vec<String>,
) {
    if let Some(val) = entry.get(key) {
        if !val.is_null() {
            match val.as_f64() {
                Some(x) if x.is_finite() && x >= 0.0 => {}
                _ => issues.push(format!("{ctx}: `{key}` must be a non-negative finite number")),
            }
        }
    }
}

/// Validate a model catalog JSON document (e.g. `tauri/src/data/aaCatalog.json`):
/// checks top-level structure, required model fields (`slug`, `name`, `creator`),
/// numeric field bounds, route schema & provider references, and deduplicates slugs.
pub fn validate_model_catalog(catalog: &V) -> Result<ModelCatalogReport> {
    let root = catalog
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("model catalog root must be a JSON object"))?;
    let models = root
        .get("models")
        .and_then(V::as_array)
        .ok_or_else(|| anyhow::anyhow!("model catalog is missing a `models` array"))?;

    let mut issues = Vec::new();
    let known_providers: BTreeSet<String> = match root.get("providers") {
        Some(V::Object(map)) => map.keys().cloned().collect(),
        _ => {
            issues.push("missing or non-object top-level `providers` map".to_owned());
            BTreeSet::new()
        }
    };

    let mut seen_slugs = BTreeSet::new();
    let mut duplicate_slugs_set = BTreeSet::new();
    let mut valid_slugs = BTreeSet::new();
    let mut routable_slugs = BTreeSet::new();
    let mut deduplicated_models = Vec::new();

    for (idx, entry) in models.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            issues.push(format!("models[{idx}]: entry must be a JSON object"));
            continue;
        };
        let slug = obj
            .get("slug")
            .and_then(V::as_str)
            .map(str::trim)
            .unwrap_or("");
        if slug.is_empty() || !valid_slug(slug) {
            issues.push(format!(
                "models[{idx}]: missing or invalid `slug` (`{slug}`)"
            ));
            continue;
        }
        if !seen_slugs.insert(slug.to_owned()) {
            duplicate_slugs_set.insert(slug.to_owned());
            continue;
        }

        let ctx = format!("model `{slug}`");
        let mut entry_issues = Vec::new();
        for field in ["name", "creator"] {
            let val = obj
                .get(field)
                .and_then(V::as_str)
                .map(str::trim)
                .unwrap_or("");
            if val.is_empty() {
                entry_issues.push(format!("{ctx}: missing or empty `{field}`"));
            }
        }
        if let Some(ii) = obj.get("intelligenceIndex") {
            if !ii.is_null() && !ii.as_f64().is_some_and(f64::is_finite) {
                entry_issues.push(format!("{ctx}: `intelligenceIndex` must be a finite number"));
            }
        }
        check_optional_non_negative_num(entry, "price1mInputTokens", &ctx, &mut entry_issues);
        check_optional_non_negative_num(entry, "price1mOutputTokens", &ctx, &mut entry_issues);
        check_optional_non_negative_num(entry, "cacheHitPrice", &ctx, &mut entry_issues);
        if let Some(cw) = obj.get("contextWindowTokens") {
            if !cw.is_null() && !cw.as_f64().is_some_and(|x| x.is_finite() && x > 0.0) {
                entry_issues.push(format!("{ctx}: `contextWindowTokens` must be positive"));
            }
        }

        let mut valid_route_count = 0usize;
        if let Some(routes_val) = obj.get("routes") {
            match routes_val.as_array() {
                Some(routes) => {
                    for (ridx, route) in routes.iter().enumerate() {
                        let Some(robj) = route.as_object() else {
                            entry_issues.push(format!(
                                "{ctx}.routes[{ridx}]: route must be a JSON object"
                            ));
                            continue;
                        };
                        let provider_id = robj
                            .get("providerId")
                            .and_then(V::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let mut provider_ok = true;
                        if provider_id.is_empty() {
                            entry_issues.push(format!(
                                "{ctx}.routes[{ridx}]: missing or empty `providerId`"
                            ));
                            provider_ok = false;
                        } else if !known_providers.is_empty()
                            && !known_providers.contains(provider_id)
                        {
                            entry_issues.push(format!(
                                "{ctx}.routes[{ridx}]: unknown `providerId` `{provider_id}`"
                            ));
                            provider_ok = false;
                        }
                        let mut has_api_model_id = false;
                        match robj.get("apiModelId") {
                            Some(V::String(s)) if !s.trim().is_empty() => {
                                has_api_model_id = true;
                            }
                            Some(V::Null) | None => {
                                let id_source = robj
                                    .get("idSource")
                                    .and_then(V::as_str)
                                    .unwrap_or("none");
                                if id_source != "none" {
                                    entry_issues.push(format!(
                                        "{ctx}.routes[{ridx}]: null `apiModelId` requires `idSource: \"none\"` (got `{id_source}`)"
                                    ));
                                }
                            }
                            _ => {
                                entry_issues.push(format!(
                                    "{ctx}.routes[{ridx}]: `apiModelId` must be a non-empty string or null"
                                ));
                            }
                        }
                        if provider_ok && has_api_model_id {
                            valid_route_count += 1;
                        }
                    }
                }
                None => {
                    entry_issues.push(format!("{ctx}: `routes` must be an array"));
                }
            }
        }

        if entry_issues.is_empty() {
            valid_slugs.insert(slug.to_owned());
            if valid_route_count > 0 {
                routable_slugs.insert(slug.to_owned());
            }
            deduplicated_models.push(entry.clone());
        } else {
            issues.extend(entry_issues);
        }
    }

    Ok(ModelCatalogReport {
        deduplicated_models,
        duplicate_slugs: duplicate_slugs_set.into_iter().collect(),
        issues,
        valid_slugs,
        routable_slugs,
    })
}

/// Validate an individual generated AA harness config (`configs/aa/*.json`).
pub fn validate_aa_config_entry(path: &Path, value: &V) -> Vec<String> {
    let label = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("<config>");
    let Some(obj) = value.as_object() else {
        return vec![format!("{label}: config must be a JSON object")];
    };
    let mut issues = Vec::new();
    for field in ["name", "aa_slug", "provider", "model", "api_key_env"] {
        let v = obj
            .get(field)
            .and_then(V::as_str)
            .map(str::trim)
            .unwrap_or("");
        if v.is_empty() {
            issues.push(format!("{label}: missing or empty `{field}`"));
        }
    }
    if let Some(slug) = obj.get("aa_slug").and_then(V::as_str) {
        if !slug.is_empty() && !valid_slug(slug) {
            issues.push(format!("{label}: invalid `aa_slug` `{slug}`"));
        }
    }
    for num_field in [
        "max_iters",
        "max_output_tokens",
        "lean_timeout_sec",
        "token_cap_per_problem",
    ] {
        if let Some(val) = obj.get(num_field) {
            if !val.as_i64().is_some_and(|x| x > 0) {
                issues.push(format!("{label}: `{num_field}` must be a positive integer"));
            }
        }
    }
    issues
}

/// Cross-check parity report comparing `configs/aa/*.json` against `tauri/src/data/aaCatalog.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigCatalogParityReport {
    pub catalog_report: ModelCatalogReport,
    pub config_files_checked: usize,
    pub config_issues: Vec<String>,
    pub duplicate_config_names: Vec<String>,
    /// `aa_slug` values referenced in `configs/aa/*.json` that do not exist in `aaCatalog.json`.
    pub orphan_config_slugs: Vec<String>,
    /// Routable model slugs in `aaCatalog.json` that have no config in `configs/aa/*.json`.
    pub missing_config_slugs: Vec<String>,
    /// Unique `aa_slug` values discovered across `configs/aa/*.json`.
    pub config_slugs: BTreeSet<String>,
}

impl ConfigCatalogParityReport {
    pub fn has_drift(&self) -> bool {
        !self.catalog_report.is_valid()
            || !self.config_issues.is_empty()
            || !self.duplicate_config_names.is_empty()
            || !self.orphan_config_slugs.is_empty()
            || !self.missing_config_slugs.is_empty()
    }

    pub fn to_json(&self) -> V {
        json!({
            "has_drift": self.has_drift(),
            "config_files_checked": self.config_files_checked,
            "config_slug_count": self.config_slugs.len(),
            "orphan_config_slugs": self.orphan_config_slugs,
            "missing_config_slugs": self.missing_config_slugs,
            "duplicate_config_names": self.duplicate_config_names,
            "config_issues": self.config_issues,
            "catalog_report": self.catalog_report.to_json(),
        })
    }
}

/// Validate `aaCatalog.json` and cross-check all `configs/aa/*.json` files against it.
pub fn check_aa_catalog_parity(
    configs_aa_dir: &Path,
    aa_catalog_path: &Path,
) -> Result<ConfigCatalogParityReport> {
    let catalog_json = read(aa_catalog_path)?;
    let catalog_report = validate_model_catalog(&catalog_json)?;

    let mut config_issues = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut duplicate_names = BTreeSet::new();
    let mut config_slugs = BTreeSet::new();
    let mut config_files_checked = 0usize;

    for path in entries(configs_aa_dir)? {
        if !path.extension().is_some_and(|ext| ext == "json") {
            continue;
        }
        config_files_checked += 1;
        match read(&path) {
            Ok(v) => {
                let issues = validate_aa_config_entry(&path, &v);
                config_issues.extend(issues);
                let name = s(&v, "name").trim();
                if !name.is_empty() && !seen_names.insert(name.to_owned()) {
                    duplicate_names.insert(name.to_owned());
                }
                let slug = s(&v, "aa_slug").trim();
                if !slug.is_empty() {
                    config_slugs.insert(slug.to_owned());
                }
            }
            Err(e) => {
                config_issues.push(format!("{}: {e:#}", path.display()));
            }
        }
    }

    let orphan_config_slugs: Vec<String> = config_slugs
        .difference(&catalog_report.valid_slugs)
        .cloned()
        .collect();
    let missing_config_slugs: Vec<String> = catalog_report
        .routable_slugs
        .difference(&config_slugs)
        .cloned()
        .collect();

    Ok(ConfigCatalogParityReport {
        catalog_report,
        config_files_checked,
        config_issues,
        duplicate_config_names: duplicate_names.into_iter().collect(),
        orphan_config_slugs,
        missing_config_slugs,
        config_slugs,
    })
}

/// Optionally cross-check `<repo_root>/configs/aa/` against
/// `<repo_root>/tauri/src/data/aaCatalog.json` when both exist on disk.
/// Returns `Ok(None)` if either path is absent.
pub fn check_repo_aa_parity(repo_root: &Path) -> Result<Option<ConfigCatalogParityReport>> {
    let configs_aa = repo_root.join("configs/aa");
    let aa_catalog = repo_root.join("tauri/src/data/aaCatalog.json");
    if !configs_aa.is_dir() || !aa_catalog.is_file() {
        return Ok(None);
    }
    check_aa_catalog_parity(&configs_aa, &aa_catalog).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;

    fn sample_valid_model_catalog() -> V {
        json!({
            "source": "Artificial Analysis Test",
            "providers": {
                "anthropic": { "name": "Claude", "wire": "anthropic" },
                "openrouter": { "name": "OpenRouter", "wire": "openai_compat" }
            },
            "models": [
                {
                    "slug": "claude-sonnet-5-6",
                    "name": "Claude Sonnet 5.6",
                    "creator": "Anthropic",
                    "intelligenceIndex": 59.3,
                    "price1mInputTokens": 2.0,
                    "price1mOutputTokens": 10.0,
                    "cacheHitPrice": 0.1,
                    "contextWindowTokens": 1000000,
                    "routes": [
                        { "providerId": "anthropic", "apiModelId": "claude-sonnet-5.6" },
                        { "providerId": "openrouter", "apiModelId": "anthropic/claude-sonnet-5.6" }
                    ]
                },
                {
                    "slug": "unroutable-preview",
                    "name": "Unroutable Preview",
                    "creator": "Lab",
                    "intelligenceIndex": null,
                    "price1mInputTokens": null,
                    "routes": []
                }
            ]
        })
    }

    #[test]
    fn validate_model_catalog_accepts_valid_entries() -> Result<()> {
        let report = validate_model_catalog(&sample_valid_model_catalog())?;
        assert!(report.is_valid(), "unexpected issues: {:?}", report.issues);
        assert_eq!(report.deduplicated_models.len(), 2);
        assert!(report.valid_slugs.contains("claude-sonnet-5-6"));
        assert!(report.valid_slugs.contains("unroutable-preview"));
        assert!(report.routable_slugs.contains("claude-sonnet-5-6"));
        assert!(!report.routable_slugs.contains("unroutable-preview"));
        assert!(report.duplicate_slugs.is_empty());
        Ok(())
    }

    #[test]
    fn validate_model_catalog_deduplicates_slugs_and_flags_schema_errors() -> Result<()> {
        let raw = json!({
            "providers": {
                "anthropic": { "name": "Claude" }
            },
            "models": [
                {
                    "slug": "model-a",
                    "name": "Model A First",
                    "creator": "OrgA",
                    "routes": [{ "providerId": "anthropic", "apiModelId": "model-a-v1" }]
                },
                {
                    "slug": "model-a",
                    "name": "Model A Duplicate",
                    "creator": "OrgA",
                    "routes": [{ "providerId": "anthropic", "apiModelId": "model-a-v2" }]
                },
                {
                    "slug": "../bad-slug",
                    "name": "Traversal",
                    "creator": "Evil"
                },
                {
                    "slug": "bad-fields",
                    "name": "",
                    "creator": "OrgB",
                    "price1mInputTokens": -5.0,
                    "contextWindowTokens": 0,
                    "routes": [
                        { "providerId": "unknown-provider", "apiModelId": "" }
                    ]
                }
            ]
        });
        let report = validate_model_catalog(&raw)?;
        assert!(!report.is_valid());
        assert_eq!(report.duplicate_slugs, vec!["model-a".to_owned()]);
        assert_eq!(report.deduplicated_models.len(), 1);
        assert_eq!(s(&report.deduplicated_models[0], "name"), "Model A First");
        assert!(report.issues.iter().any(|i| i.contains("../bad-slug")));
        assert!(report.issues.iter().any(|i| i.contains("missing or empty `name`")));
        assert!(report.issues.iter().any(|i| i.contains("price1mInputTokens")));
        assert!(report.issues.iter().any(|i| i.contains("contextWindowTokens")));
        assert!(report.issues.iter().any(|i| i.contains("unknown `providerId`")));
        assert!(report.issues.iter().any(|i| i.contains("`apiModelId` must be a non-empty string or null")));
        Ok(())
    }

    #[test]
    fn validate_model_catalog_rejects_non_object_or_missing_models() {
        assert!(validate_model_catalog(&json!([])).is_err());
        assert!(validate_model_catalog(&json!({"providers": {}})).is_err());
    }

    #[test]
    fn check_aa_catalog_parity_clean_and_drift_detection() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let configs_dir = tmp.path().join("configs/aa");
        let catalog_path = tmp.path().join("tauri/src/data/aaCatalog.json");
        fs::create_dir_all(&configs_dir)?;
        if let Some(p) = catalog_path.parent() {
            fs::create_dir_all(p)?;
        }

        // 1. Clean parity case
        fs::write(
            &catalog_path,
            serde_json::to_string_pretty(&sample_valid_model_catalog())?,
        )?;
        fs::write(
            configs_dir.join("aa_claude_sonnet_5_6__anthropic.json"),
            serde_json::to_string_pretty(&json!({
                "name": "aa_claude_sonnet_5_6__anthropic",
                "aa_slug": "claude-sonnet-5-6",
                "provider": "anthropic",
                "model": "claude-sonnet-5.6",
                "api_key_env": "ANTHROPIC_API_KEY",
                "max_iters": 3,
                "max_output_tokens": 4096,
                "lean_timeout_sec": 240,
                "token_cap_per_problem": 30000
            }))?,
        )?;

        let clean = check_repo_aa_parity(tmp.path())?
            .ok_or_else(|| anyhow::anyhow!("expected parity report"))?;
        assert!(!clean.has_drift(), "unexpected drift: {}", clean.to_json());
        assert_eq!(clean.config_files_checked, 1);
        assert!(clean.orphan_config_slugs.is_empty());
        assert!(clean.missing_config_slugs.is_empty());

        // 2. Drift case: add orphan slug, duplicate config name, invalid schema, and missing routable slug
        let mut drifted_catalog = sample_valid_model_catalog();
        drifted_catalog["models"]
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("models array missing"))?
            .push(json!({
                "slug": "missing-route-model",
                "name": "Missing Route Model",
                "creator": "Lab",
                "routes": [{ "providerId": "openrouter", "apiModelId": "lab/missing" }]
            }));
        fs::write(
            &catalog_path,
            serde_json::to_string_pretty(&drifted_catalog)?,
        )?;
        fs::write(
            configs_dir.join("aa_orphan__openrouter.json"),
            serde_json::to_string_pretty(&json!({
                "name": "aa_claude_sonnet_5_6__anthropic",
                "aa_slug": "orphan-model-slug",
                "provider": "openai_compat",
                "model": "",
                "api_key_env": "OPENROUTER_API_KEY",
                "max_iters": 0
            }))?,
        )?;

        let drifted = check_aa_catalog_parity(&configs_dir, &catalog_path)?;
        assert!(drifted.has_drift());
        assert_eq!(drifted.orphan_config_slugs, vec!["orphan-model-slug"]);
        assert_eq!(drifted.missing_config_slugs, vec!["missing-route-model"]);
        assert_eq!(
            drifted.duplicate_config_names,
            vec!["aa_claude_sonnet_5_6__anthropic"]
        );
        assert!(drifted.config_issues.iter().any(|i| i.contains("`model`")));
        assert!(drifted.config_issues.iter().any(|i| i.contains("`max_iters`")));
        Ok(())
    }

    #[test]
    fn check_repo_aa_parity_returns_none_when_paths_absent() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        assert!(check_repo_aa_parity(tmp.path())?.is_none());
        Ok(())
    }

    #[test]
    fn check_workspace_aa_catalog_when_present() -> Result<()> {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing workspace root"))?;
        if let Some(report) = check_repo_aa_parity(repo_root)? {
            assert!(
                report.catalog_report.is_valid(),
                "workspace aaCatalog.json schema issues: {:?}",
                report.catalog_report.issues
            );
            assert!(
                report.config_issues.is_empty(),
                "workspace configs/aa schema issues: {:?}",
                report.config_issues
            );
            assert!(
                report.orphan_config_slugs.is_empty(),
                "orphan configs/aa slugs: {:?}",
                report.orphan_config_slugs
            );
            assert!(
                report.missing_config_slugs.is_empty(),
                "missing configs/aa for routable slugs: {:?}",
                report.missing_config_slugs
            );
            assert!(report.config_files_checked > 0);
        }
        Ok(())
    }

    #[test]
    fn problem_catalog_parses_deduplicates_and_scores_offline() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("data/settled_elsewhere"))?;
        fs::create_dir_all(root.join("content"))?;
        fs::create_dir_all(root.join("statements"))?;

        fs::write(
            root.join("statements/mo-9001.lean"),
            "theorem main : True := by sorry\n",
        )?;
        // Initialize a minimal local git repo so `git ls-tree HEAD statements` succeeds offline.
        let run_git = |args: &[&str]| -> Result<()> {
            let out = Command::new("git").arg("-C").arg(root).args(args).output()?;
            anyhow::ensure!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        run_git(&["init", "-q"])?;
        run_git(&["config", "user.email", "test@example.com"])?;
        run_git(&["config", "user.name", "Test"])?;
        run_git(&["add", "statements/mo-9001.lean"])?;
        run_git(&["-c", "commit.gpgsign=false", "commit", "-q", "-m", "add statement"])?;

        fs::write(
            root.join("data/utility.json"),
            serde_json::to_string(&json!({ "erdos-1": 80 }))?,
        )?;
        fs::write(
            root.join("data/twins.json"),
            serde_json::to_string(&json!([["mo-9001", "mse-9002"]]))?,
        )?;
        fs::write(
            root.join("data/statements.json"),
            serde_json::to_string(&json!({ "erdos-1": true }))?,
        )?;
        fs::write(
            root.join("content/open_review.json"),
            serde_json::to_string(&json!({
                "known": { "settled-open": true },
                "confirmed": { "still-open": true }
            }))?,
        )?;
        fs::write(
            root.join("data/status_overrides.json"),
            serde_json::to_string(&json!({
                "entries": [{ "id": "override-solved", "status": "solved" }]
            }))?,
        )?;
        fs::write(
            root.join("data/catalog.json"),
            serde_json::to_string(&json!({
                "problems": [
                    {
                        "id": "erdos-1",
                        "title": "Primary Erdos",
                        "source": "Erdős Problems",
                        "kind": "open",
                        "difficulty": 60,
                        "prize": "$1,000"
                    },
                    {
                        "id": "erdos-1.variants.a",
                        "title": "Variant",
                        "source": "Erdős Problems",
                        "kind": "open",
                        "difficulty": 50,
                        "erdosState": "proved"
                    },
                    {
                        "id": "erdos-2",
                        "title": "Proved Erdos",
                        "source": "Erdős Problems",
                        "kind": "open",
                        "difficulty": 50,
                        "erdosState": "proved"
                    },
                    {
                        "id": "settled-open",
                        "title": "Settled via review",
                        "source": "MathOverflow",
                        "kind": "open",
                        "difficulty": 50
                    },
                    {
                        "id": "override-solved",
                        "title": "Solved override",
                        "source": "MathOverflow",
                        "kind": "open",
                        "difficulty": 50
                    }
                ]
            }))?,
        )?;
        fs::write(
            root.join("data/extra.json"),
            serde_json::to_string(&json!({
                "problems": [
                    {
                        "id": "erdos-1",
                        "title": "Duplicate Erdos should be ignored",
                        "source": "OEIS",
                        "kind": "unformalized",
                        "difficulty": 10
                    },
                    {
                        "id": "mo-9001",
                        "title": "Promoted via tracked statement",
                        "source": "MathOverflow",
                        "kind": "unformalized",
                        "difficulty": 55
                    }
                ]
            }))?,
        )?;
        fs::write(
            root.join("data/extra2.json"),
            serde_json::to_string(&json!({
                "sources": ["TestSource"],
                "rows": [
                    ["extra2-1", "Extra2 Prob", 0, null, null, null, null, 45, 52, null, null, 3]
                ]
            }))?,
        )?;
        let gz_file = fs::File::create(root.join("data/extra3.json.gz"))?;
        let mut enc = GzEncoder::new(gz_file, Compression::default());
        enc.write_all(
            serde_json::to_string(&json!({
                "rows": [
                    [9001, "Duplicate MO from extra3", null, null, 40, null, 2],
                    [9002, "Fresh MO from extra3", null, null, 40, null, 2]
                ]
            }))?
            .as_bytes(),
        )?;
        enc.finish()?;

        let (probs, _curated, twins) = catalog(root)?;
        // Deduplication: `erdos-1` keeps the catalog.json entry, not extra.json
        assert_eq!(s(&probs["erdos-1"], "title"), "Primary Erdos");
        assert_eq!(probs["erdos-1"]["utility"].as_i64(), Some(80));
        assert!(probs["erdos-1"]["points"].as_i64().unwrap_or(0) > 0);
        // Variant inherits curated parent utility - 20 and stays `open` despite erdosState
        assert_eq!(probs["erdos-1.variants.a"]["utility"].as_i64(), Some(60));
        assert_eq!(s(&probs["erdos-1.variants.a"], "kind"), "open");
        // Non-variant proved Erdos demoted to `known`
        assert_eq!(s(&probs["erdos-2"], "kind"), "known");
        // Settled via review and override
        assert_eq!(s(&probs["settled-open"], "kind"), "known");
        assert_eq!(s(&probs["override-solved"], "kind"), "known");
        // Promoted from unformalized -> open because git tracks statements/mo-9001.lean
        assert_eq!(s(&probs["mo-9001"], "kind"), "open");
        assert_eq!(probs["mo-9001"]["formalizedHere"], json!(true));
        // Deduplication: extra3 row 9001 did not overwrite extra.json `mo-9001`
        assert_eq!(s(&probs["mo-9001"], "title"), "Promoted via tracked statement");
        // Unformalized entries from extra2 and extra3.json.gz
        assert_eq!(probs["extra2-1"]["points"].as_i64(), Some(0));
        assert_eq!(s(&probs["mo-9002"], "kind"), "unformalized");
        // Twins map is symmetric
        assert_eq!(twins.get("mo-9001").map(String::as_str), Some("mse-9002"));
        assert_eq!(twins.get("mse-9002").map(String::as_str), Some("mo-9001"));
        Ok(())
    }
}

