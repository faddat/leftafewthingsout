# LeftAFewThingsOut Documentation Index

- [Root README](../README.md) — Quickstart, architecture diagram, and crate index.
- [100-Recommendation Completion Matrix](RECOMMENDATIONS_100_AUDIT.md) — Authoritative audit mapping all 100 recommendations (#1–#100) to files on `main` and verification methods.
- [Public Nodes & Protocol Fees](../PUBLIC_NODES.md) — 10% (`1000 bps`) protocol fee accounting, registration, leasing, and settlement.
- [Transport Architecture & Security Boundaries](TRANSPORTS.md) — Iroh ALPN isolation, IPv4/IPv6/mDNS/`fe80::` behavior, signed `GatewayManifest`, and ticket rotation.
- [Canonical Model Catalog Schema](CATALOG_SCHEMA.md) — Schema and synchronization guide for `aaCatalog.json`, `hf_repos.json`, and `configs/aa/*.json`.
- [CI/CD & Developer Tooling Guide](CI_GUIDE.md) — GitHub Actions workflows, Dependabot, `justfile`, `SHA256SUMS.txt` attestations, and release signing secrets.
- [Lab Notes Index](LAB_NOTES_INDEX.md) — Chronological and thematic quick-jump index for [`LAB_NOTES.md`](../LAB_NOTES.md).
- [Lab Notes](../LAB_NOTES.md) — Historical campaign notes and milestones.
- [Rust Throughput Benchmarks](../benchmarks/RUST_THROUGHPUT.md) — Apples-to-apples A085053 CPU vs. GPU benchmarks and `run_bench.sh` JSON schema.
- [Hub OpenAPI Specification](api/hub-v1.openapi.yaml) — HTTP API schema for `hub-rs` (`v1`).
- [Releasing Checklist](RELEASING.md) — Pre-tag validation, signing, checksums, and public ticket publishing.
- [Security Policy](../SECURITY.md) — Vulnerability disclosure and secret hygiene.
- [Contributing Guide](../CONTRIBUTING.md) — Local test/lint commands and coding standards.
- [Lean Toolchain Pins](../configs/lean-toolchain.pins) — Pinned Lean 4, Mathlib, and `formal-conjectures` revisions.
