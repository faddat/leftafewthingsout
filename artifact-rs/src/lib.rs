use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
const CHUNK: usize = 262144;
fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").into()
}
fn git_blob(data: &[u8]) -> String {
    let mut hash = sha1::Sha1::new();
    hash.update(format!("blob {}\0", data.len()));
    hash.update(data);
    format!("{:x}", hash.finalize())
}
fn escape(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}
fn cid(data: &[u8]) -> Result<String> {
    if data.len() > CHUNK {
        let mut input = tempfile::tempfile()?;
        input.write_all(data)?;
        use std::io::{Seek, SeekFrom};
        input.seek(SeekFrom::Start(0))?;
        let result = Command::new(env::var("LTS_IPFS_BIN").unwrap_or_else(|_| "ipfs".into()))
            .args([
                "--offline",
                "add",
                "--only-hash",
                "--cid-version=1",
                "--raw-leaves",
                "-Q",
            ])
            .stdin(Stdio::from(input))
            .output()
            .context(
                "large artifact requires locally installed IPFS and an initialized IPFS_PATH",
            )?;
        if !result.status.success() {
            bail!(
                "offline IPFS failed: {}",
                String::from_utf8_lossy(&result.stderr)
            )
        }
        return Ok(String::from_utf8(result.stdout)?.trim().into());
    }
    let mut raw = vec![1, 0x55, 0x12, 0x20];
    raw.extend_from_slice(&Sha256::digest(data));
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    let (mut acc, mut bits) = (0u32, 0usize);
    let mut out = String::from("b");
    for byte in raw {
        acc = (acc << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(alphabet[((acc >> bits) & 31) as usize] as char)
        }
    }
    if bits > 0 {
        out.push(alphabet[((acc << (5 - bits)) & 31) as usize] as char)
    }
    Ok(out)
}
fn normalize(text: &str) -> Vec<u8> {
    let c: Vec<char> = text.chars().collect();
    let (mut i, mut depth, mut string) = (0, 0, false);
    let mut out = String::new();
    while i < c.len() {
        let a = c[i];
        let b = c.get(i + 1).copied();
        if depth > 0 {
            if a == '/' && b == Some('-') {
                depth += 1;
                i += 2
            } else if a == '-' && b == Some('/') {
                depth -= 1;
                i += 2
            } else {
                i += 1
            }
            continue;
        }
        if string {
            out.push(a);
            if a == '\\' && b.is_some() {
                out.push(b.unwrap());
                i += 2
            } else {
                if a == '"' {
                    string = false
                }
                i += 1
            }
            continue;
        }
        if a == '"' {
            string = true;
            out.push(a);
            i += 1
        } else if a == '/' && b == Some('-') {
            depth = 1;
            i += 2
        } else if a == '-' && b == Some('-') {
            while i < c.len() && c[i] != '\n' {
                i += 1
            }
            out.push(' ')
        } else {
            out.push(a);
            i += 1
        }
    }
    out.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .into_bytes()
}
fn pid(title: &str) -> Option<String> {
    static TITLE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static ID: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let t = title.trim();
    if t.is_empty() || t.to_lowercase().contains("[batch]") {
        return None;
    }
    let re = TITLE.get_or_init(|| Regex::new(r"(?i)^(?:statement|proof|reduction)\s*:\s*([A-Za-z0-9_.'-]+)").unwrap());
    let p = re.captures(t).map(|c| c[1].to_string()).or_else(|| {
        t.split(':')
            .next()?
            .split_whitespace()
            .next()
            .map(str::to_owned)
    })?;
    if ID.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.'-]+$").unwrap()).is_match(&p) {
        Some(p)
    } else {
        None
    }
}
fn guess(title: &str, id: &str) -> String {
    static RED: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let dir = if title.trim().to_lowercase().starts_with("statement:") {
        "statements"
    } else if RED.get_or_init(|| Regex::new(r"\.R\d+$").unwrap()).is_match(id) {
        "reductions"
    } else {
        "proofs"
    };
    format!("{dir}/{id}.lean")
}
#[derive(Clone)]
struct Artifact {
    n: u64,
    author: String,
    created: String,
    state: String,
    pid: String,
    path: String,
    source: String,
    data: Vec<u8>,
    norm: Vec<u8>,
    cid: String,
    ncid: String,
}
struct Config {
    input: PathBuf,
    out: PathBuf,
    exports: PathBuf,
    author: String,
}
fn config(args: &[String]) -> Result<Config> {
    let mut input = None;
    let mut out = PathBuf::from("artifact-report");
    let mut exports = PathBuf::from("pr_exports");
    let mut author = "faddat".to_string();
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1).context("option requires a value")?;
        match args[i].as_str() {
            "--input" => input = Some(PathBuf::from(value)),
            "--out" => out = PathBuf::from(value),
            "--exports" => exports = PathBuf::from(value),
            "--author" => author = value.clone(),
            _ => bail!("unknown option {}", args[i]),
        }
        i += 2
    }
    Ok(Config {
        input: input.context("--input <local metadata.json|jsonl|tsv> is required")?,
        out,
        exports,
        author,
    })
}
fn metadata(path: &Path) -> Result<Vec<Value>> {
    let data = fs::read_to_string(path)?;
    if data.trim_start().starts_with('[') {
        Ok(serde_json::from_str::<Value>(&data)?
            .as_array()
            .context("expected array")?
            .clone())
    } else {
        data.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(Into::into))
            .collect()
    }
}
fn load(c: &Config) -> Result<Vec<Artifact>> {
    let valid_path = Regex::new(r"^(proofs|reductions|statements)/[A-Za-z0-9_.'-]+\.lean$")?;
    let mut out = vec![];
    let mut seen = HashSet::new();
    for v in metadata(&c.input)? {
        let n = v["number"]
            .as_u64()
            .or_else(|| v["n"].as_u64())
            .context("metadata requires number or n")?;
        let title = if v["title"].is_string() {
            s(&v, "title")
        } else {
            s(&v, "t")
        };
        let explicit = s(&v, "path");
        let paths: Vec<String> = if !explicit.is_empty() {
            vec![explicit]
        } else if let Some(paths) = v["paths"].as_array() {
            paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        } else {
            let Some(id) = pid(&title) else { continue };
            vec![guess(&title, &id)]
        };
        let author = if let Some(a) = v["author"].as_str() {
            a.to_string()
        } else if v["author"]["login"].is_string() {
            s(&v["author"], "login")
        } else {
            s(&v, "a")
        };
        if author.is_empty() {
            bail!("PR {n}: missing author; attribution cannot be inferred")
        }
        let created = if v["createdAt"].is_string() {
            s(&v, "createdAt")
        } else {
            s(&v, "c")
        };
        let state = if v["state"].is_string() {
            s(&v, "state")
        } else {
            s(&v, "s")
        };
        for path in paths {
            if !valid_path.is_match(&path) {
                bail!("invalid path {path}")
            }
            if !seen.insert((n, path.clone())) {
                continue;
            }
            let local = if let Some(f) = v["local_file"].as_str() {
                let p = PathBuf::from(f);
                if p.is_absolute() {
                    p
                } else {
                    c.input.parent().unwrap_or(Path::new(".")).join(p)
                }
            } else {
                c.exports.join(n.to_string()).join(&path)
            };
            let data = fs::read(&local).with_context(|| {
                format!("missing local artifact {} for PR {n}", local.display())
            })?;
            let norm = normalize(&String::from_utf8_lossy(&data));
            let id = path
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".lean")
                .into();
            out.push(Artifact {
                n,
                author: author.clone(),
                created: created.clone(),
                state: state.clone(),
                pid: id,
                path,
                source: s(&v, "source"),
                cid: cid(&data)?,
                ncid: cid(&norm)?,
                data,
                norm,
            });
        }
    }
    Ok(out)
}
fn write_tsv(path: &Path, columns: &[&str], rows: &[Vec<String>]) -> Result<()> {
    let mut w = csv::WriterBuilder::new().delimiter(b'\t').from_path(path)?;
    w.write_record(columns)?;
    for row in rows {
        w.write_record(row)?
    }
    w.flush()?;
    Ok(())
}
fn markdown(path: &Path, title: &str, columns: &[&str], rows: &[Vec<String>]) -> Result<()> {
    let mut text=format!("# {title}\n\nLocal snapshot report; {} matching rows. Identical bytes do not establish authorship, derivation, or misconduct. Normalized matches use a text heuristic, not Lean semantic equivalence.\n\n",rows.len());
    text.push_str(&format!(
        "| {} |\n| {} |\n",
        columns.join(" | "),
        vec!["---"; columns.len()].join(" | ")
    ));
    for row in rows {
        text.push_str(&format!(
            "| {} |\n",
            row.iter()
                .map(|s| escape(s))
                .collect::<Vec<_>>()
                .join(" | ")
        ))
    }
    fs::write(path, text)?;
    Ok(())
}
fn run_audit(c: &Config, art: &[Artifact]) -> Result<()> {
    let ours: Vec<_> = art.iter().filter(|a| a.author == c.author).collect();
    let others: Vec<_> = art.iter().filter(|a| a.author != c.author).collect();
    let cols = [
        "source",
        "ref",
        "path",
        "exact_cidv1",
        "norm_cidv1",
        "bytes",
        "norm_chars",
    ];
    for (name, group) in [("faddat_cids.tsv", &ours), ("others_cids.tsv", &others)] {
        let rows: Vec<_> = group
            .iter()
            .map(|a| {
                vec![
                    a.source.clone(),
                    format!("PR#{}", a.n),
                    a.path.clone(),
                    a.cid.clone(),
                    a.ncid.clone(),
                    a.data.len().to_string(),
                    a.norm.len().to_string(),
                ]
            })
            .collect();
        write_tsv(&c.out.join(name), &cols, &rows)?;
    }
    let mut exact: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    let mut norm: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    for a in others {
        exact.entry(&a.cid).or_default().push(a);
        norm.entry(&a.ncid).or_default().push(a)
    }
    let mut rows = vec![];
    for a in ours {
        let exacts: Vec<_> = exact
            .get(a.cid.as_str())
            .into_iter()
            .flatten()
            .filter(|b| a.data == b.data)
            .collect();
        let (kind, matches) = if !exacts.is_empty() {
            ("EXACT", exacts)
        } else {
            (
                "NORMALIZED",
                norm.get(a.ncid.as_str())
                    .into_iter()
                    .flatten()
                    .filter(|b| a.norm == b.norm)
                    .collect(),
            )
        };
        for b in matches {
            rows.push(vec![
                kind.into(),
                a.source.clone(),
                format!("PR#{}", a.n),
                a.path.clone(),
                b.source.clone(),
                b.path.clone(),
                a.cid.clone(),
                a.ncid.clone(),
                a.data.len().to_string(),
                a.norm.len().to_string(),
            ]);
        }
    }
    let cols = [
        "match_type",
        "faddat_source",
        "faddat_ref",
        "faddat_path",
        "other_source",
        "other_path",
        "exact_cidv1",
        "norm_cidv1",
        "bytes",
        "norm_chars",
    ];
    write_tsv(&c.out.join("matching_cids.tsv"), &cols, &rows)?;
    markdown(
        &c.out.join("matching_cids_report.md"),
        "Local IPFS CID match audit",
        &cols,
        &rows,
    )
}
fn cross(c: &Config, art: &[Artifact]) -> Result<()> {
    let mut by_pid: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    for a in art {
        if a.created.is_empty() {
            bail!("PR {} missing createdAt", a.n)
        }
        by_pid.entry(&a.pid).or_default().push(a)
    }
    let mut rows = vec![];
    for group in by_pid.values() {
        for a in group.iter().filter(|a| a.author == c.author) {
            for b in group
                .iter()
                .filter(|b| b.author != c.author && b.created < a.created)
            {
                let kind = if a.data == b.data {
                    "EXACT"
                } else if a.norm == b.norm {
                    "NORMALIZED"
                } else {
                    continue;
                };
                rows.push(vec![
                    kind.into(),
                    a.pid.clone(),
                    a.path.clone(),
                    a.n.to_string(),
                    a.state.clone(),
                    a.created.clone(),
                    b.author.clone(),
                    b.n.to_string(),
                    b.state.clone(),
                    b.created.clone(),
                    a.cid.clone(),
                    a.ncid.clone(),
                    a.data.len().to_string(),
                    a.norm.len().to_string(),
                ]);
            }
        }
    }
    let cols = [
        "match_type",
        "pid",
        "path",
        "faddat_pr",
        "faddat_state",
        "faddat_created",
        "other_author",
        "other_pr",
        "other_state",
        "other_created",
        "exact_cidv1",
        "norm_cidv1",
        "bytes",
        "norm_chars",
    ];
    write_tsv(&c.out.join("cross_pr_matching_cids.tsv"), &cols, &rows)?;
    markdown(
        &c.out.join("cross_pr_matching_cids.md"),
        "Earlier cross-author local artifact matches",
        &cols,
        &rows,
    )
}
fn repo_audit(c: &Config, art: &[Artifact]) -> Result<()> {
    let mut groups: BTreeMap<&str, Vec<&Artifact>> = BTreeMap::new();
    for a in art {
        if a.created.is_empty() {
            bail!("PR {} missing createdAt", a.n)
        }
        groups.entry(&a.cid).or_default().push(a)
    }
    let mut rows = vec![];
    for group in groups.values_mut() {
        group.sort_by(|a, b| (&a.created, a.n).cmp(&(&b.created, b.n)));
        let first = group[0];
        for later in group.iter().skip(1) {
            if later.author == first.author
                || later.created <= first.created
                || later.data != first.data
            {
                continue;
            }
            rows.push(vec![
                later.cid.clone(),
                later.data.len().to_string(),
                later.path.clone(),
                first.author.clone(),
                first.n.to_string(),
                first.state.clone(),
                first.created.clone(),
                later.author.clone(),
                later.n.to_string(),
                later.state.clone(),
                later.created.clone(),
                git_blob(&later.data),
            ]);
        }
    }
    rows.sort_by(|a, b| {
        a[7].to_lowercase()
            .cmp(&b[7].to_lowercase())
            .then_with(|| {
                b[1].parse::<usize>()
                    .unwrap()
                    .cmp(&a[1].parse::<usize>().unwrap())
            })
            .then_with(|| a[10].cmp(&b[10]))
    });
    let cols = [
        "cid",
        "bytes",
        "path",
        "first_author",
        "first_pr",
        "first_state",
        "first_created",
        "second_author",
        "second_pr",
        "second_state",
        "second_created",
        "blob_oid",
    ];
    write_tsv(&c.out.join("all_exact_matching_cids.tsv"), &cols, &rows)?;
    let mut summary: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new();
    for r in &rows {
        let b = r[1].parse::<usize>()?;
        let v = summary.entry(r[7].clone()).or_default();
        v.0 += usize::from(b >= 1000);
        v.1 += 1;
        v.2 = v.2.max(b);
        v.3 += usize::from(b >= 1000 && r[9] == "MERGED");
    }
    let mut summary: Vec<_> = summary.into_iter().collect();
    summary.sort_by(|a, b| {
        b.1 .0
            .cmp(&a.1 .0)
            .then_with(|| b.1 .1.cmp(&a.1 .1))
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    let summaries: Vec<Vec<String>> = summary
        .into_iter()
        .map(|(a, v)| {
            vec![
                a,
                v.0.to_string(),
                v.1.to_string(),
                v.2.to_string(),
                v.3.to_string(),
            ]
        })
        .collect();
    let report = c.out.join("all_exact_matching_cids_by_second_submitter.md");
    markdown(
        &report,
        "Local snapshot exact artifact matches",
        &[
            "Second submitter",
            "Matches >=1000 bytes",
            "All matches",
            "Largest bytes",
            "Merged >=1000 bytes",
        ],
        &summaries,
    )?;
    let temp = tempfile::NamedTempFile::new()?;
    markdown(temp.path(), "Detailed exact matches", &cols, &rows)?;
    let mut f = fs::OpenOptions::new().append(true).open(report)?;
    write!(f, "\n{}", fs::read_to_string(temp.path())?)?;
    Ok(())
}
fn exact_md(c: &Config) -> Result<()> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(b'\t')
        .from_path(&c.input)?;
    let header = reader.headers()?.clone();
    let index = |name: &str| {
        header
            .iter()
            .position(|s| s == name)
            .with_context(|| format!("missing column {name}"))
    };
    let typ = index("match_type")?;
    let size = index("bytes")?;
    let created = index("other_created")?;
    let pr = index("other_pr")?;
    let mut rows = vec![];
    for r in reader.records() {
        let r = r?;
        if r.get(typ) == Some("EXACT") {
            rows.push(r.iter().map(str::to_owned).collect::<Vec<_>>())
        }
    }
    for r in &rows {
        r[size].parse::<usize>()?;
        r[pr].parse::<u64>()?;
    }
    rows.sort_by(|a, b| {
        b[size]
            .parse::<usize>()
            .unwrap()
            .cmp(&a[size].parse::<usize>().unwrap())
            .then_with(|| a[created].cmp(&b[created]))
            .then_with(|| {
                a[pr]
                    .parse::<u64>()
                    .unwrap()
                    .cmp(&b[pr].parse::<u64>().unwrap())
            })
    });
    let cols: Vec<_> = header.iter().collect();
    markdown(
        &c.out.join("exact_matching_cids.md"),
        "Exact matching local artifact identifiers",
        &cols,
        &rows,
    )
}
pub fn entry(name: &str) {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|s| s == "--help" || s == "-h") {
        println!("{name} --input metadata.json|jsonl [--exports pr_exports] [--out artifact-report] [--author faddat]\nmake_exact_md instead accepts --input cross_pr_matching_cids.tsv. Local files only; see README.");
        return;
    }
    let result = (|| -> Result<()> {
        let c = config(&args)?;
        fs::create_dir_all(&c.out)?;
        if name == "make_exact_md" {
            return exact_md(&c);
        }
        let artifacts = load(&c)?;
        match name {
            "run_ipfs_cid_audit" => run_audit(&c, &artifacts),
            "audit_cross_pr_cids" => cross(&c, &artifacts),
            "repo_wide_exact_cid_audit" => repo_audit(&c, &artifacts),
            _ => bail!("unknown binary"),
        }?;
        println!(
            "Processed {} local artifacts; reports: {}",
            artifacts.len(),
            c.out.display()
        );
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("{e:#}");
        std::process::exit(1)
    }
}
