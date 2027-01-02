# Security Policy

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities, leaked
credentials, or hub/protocol exploits. Report them privately via GitHub Security
Advisories on `faddat/leftafewthingsout` or direct contact with the maintainer (`@faddat`).

## Secret Handling Rules

- **Never commit, log, or print:**
  - Iroh secret keys, private hub tickets, or control tickets (`*.ticket`, `*_ticket.txt`)
  - Coordinator secrets (`LTS_COORDINATOR_SECRET`), control bearer tokens, or node tokens
  - LLM API keys (OpenRouter, OpenAI, Anthropic, etc.) or OAuth tokens
  - SSH private keys (`id_ed25519`, `id_rsa`) or GitHub tokens (`gho_`, `ghp_`)
- Keys stay on-device (OS Keychain / Credential Manager / Keystore / Secret Service).
- Public Iroh gateways expose only the public proof endpoints; private numerical leases,
  machine control (`control-rs`), and host telemetry must remain on isolated private tunnels.

## Experimental Transports

`public-iroh-rs/transports/{ble,nym,tor}` are experimental upstream adapters and must not
be deployed in production while upstream dependency advisories remain unresolved.

## Supported Versions

Security fixes are applied to `main` and the latest tagged release (`v*` / `public-iroh-v*`).
