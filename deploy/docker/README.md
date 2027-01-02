# Local Docker Compose Sandbox

Run a self-contained local LeftAFewThingsOut stack (`hub-rs` + `worker-rs` + `visualizer`)
with a single command — no Iroh tickets, remote hosts, or API keys required.

## Quick start

From the repository root (`lts_harness/`):

```sh
docker compose -f deploy/docker/compose.yml up --build
```

Or from this directory (`deploy/docker/`):

```sh
docker compose up --build
```

Once healthy, open the loopback endpoints:

- **Hub health:** `http://127.0.0.1:7420/health`
- **Public protocol info (10% default fee to `@faddat`):** `http://127.0.0.1:7420/public/info`
- **Swarm visualizer dashboard:** `http://127.0.0.1:7431`

Verify with `curl`:

```sh
curl -fsS http://127.0.0.1:7420/health | head -c 500
curl -fsS http://127.0.0.1:7431/api/telemetry | head -c 500
```

## Architecture & security defaults

- **Loopback-only host ports:** `compose.yml` binds only `127.0.0.1:7420` (hub) and
  `127.0.0.1:7431` (visualizer) on the host. Neither port is exposed to your LAN.
- **Shared container loopback:** `worker` and `visualizer` attach to `hub`'s network
  namespace (`network_mode: "service:hub"`), so `lts-worker` talks to `http://127.0.0.1:7420`
  and satisfies its strict loopback URL guard without opening extra network surfaces.
- **Protocol fee preserved:** `iroh-cluster-hub` starts with its built-in default
  `DEFAULT_FEE_BPS=1000` (10% of verified liquid points credited to `@faddat`, 90% to the
  contributor).
- **No secrets baked into the image:** All services run as unprivileged user `lafto`
  (`uid 10001`) with `cap_drop: ALL` and `no-new-privileges:true`. On first boot, the hub
  generates an ephemeral mode-`0600` sandbox coordinator secret inside the private
  `lafto-hub-config` Docker volume.

## Configuration overrides

You can tune the sandbox worker concurrency and lease span via environment variables:

```sh
LTS_THREADS=4 LTS_SPAN=10000000 docker compose -f deploy/docker/compose.yml up --build
```

## Stopping and resetting sandbox state

Stop the stack while keeping volumes (ledger, leases, and checkpoints):

```sh
docker compose -f deploy/docker/compose.yml down
```

Stop and wipe all local sandbox volumes (fresh ledger and secret on next boot):

```sh
docker compose -f deploy/docker/compose.yml down -v
```
