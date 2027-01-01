# Offline artifact identifier reports

Rust ports of the four artifact audit scripts. These programs read local metadata
and exported artifact bytes, calculate ordinary content identifiers, verify byte
identity, and write TSV/Markdown reports. They contain no HTTP client, GitHub
credentials, git commands, publishing, or background tasks.

Build only:

```
cargo build --release --manifest-path lts_harness/artifact-rs/Cargo.toml
```

All binaries require explicit input, avoiding accidental processing of private data:

```
run_ipfs_cid_audit --input metadata.json --exports /local/pr_exports --out /local/report
 audit_cross_pr_cids --input metadata.json --exports /local/pr_exports --out /local/report
repo_wide_exact_cid_audit --input all_prs.jsonl --exports /local/pr_exports --out /local/report
make_exact_md --input /local/report/cross_pr_matching_cids.tsv --out /local/report
```

`--author` selects the reference author (default `faddat`). Historical TSV column
and output filenames retain `faddat` for compatibility even when overridden.

Input is a JSON array or JSONL records. Each artifact needs:

- `number`, `author` (string or `{ "login": "..." }`), `createdAt`, `state`;
- `path`, or `paths`, or a standard `proof: id` / `reduction: id` / `statement: id` title;
- optional `local_file` (relative to metadata file, or absolute), otherwise bytes
  are read at `--exports/<number>/<path>`;
- optional `source` for the per-author CID tables.

The original repo-wide abbreviated keys `n`, `t`, `a`, `c`, `s` also work. Creation
values must be canonical UTC ISO timestamps as in the cached GitHub metadata.
Missing files/authors fail explicitly rather than silently weakening report coverage.
Repeated PR/path records are deduplicated. A metadata record with `local_file`
should describe one artifact. No example private metadata is included in this crate.

Compatibility and scope:

- Output TSV schemas and report filenames match the original scripts. Markdown
  presentation is simplified. Repo-wide summaries retain counts at 1,000 bytes,
  all sizes, largest match, and merged submissions; detailed rows retain the first
  strictly earlier contributor and later contributors.
- All acquisition phases are deliberately offline. Provide combined author metadata
  for cross-PR reports; the old nested competing-PR cache must be flattened before
  use. This program does not refresh GitHub state or infer authors from missing data.
- Files up to 262,144 bytes use CIDv1 raw-leaf SHA-256 identifiers. Larger files
  delegate to `ipfs --offline add --only-hash --cid-version=1 --raw-leaves -Q`, using
  `LTS_IPFS_BIN` (default `ipfs`) and an existing initialized `IPFS_PATH`. No daemon,
  publishing, pinning, or repository initialization is performed.
- Exact report matches additionally require equality of the original bytes.
  Git blob identifiers use the standard blob header and SHA-1 for interoperability.
- Normalization retains the original heuristic: remove nested Lean block comments
  and line comments while recognizing quoted strings, then collapse whitespace.
  It is not a Lean parser and does not establish semantic equivalence.
- Reports describe only the supplied local snapshot. Matching bytes and submission
  timestamps do not establish authorship, derivation, or misconduct.

Only compilation was performed during migration; no audit, tests, or live commands
were run. Original sources remain in the external migration backup.
