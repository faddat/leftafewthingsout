# Standalone CPU numerical worker

Build: `cargo build --release --manifest-path lts_harness/worker-rs/Cargo.toml`.
The executable is `target/release/lts-worker` inside this crate.

Run `lts-worker lease` against an **already running local Iroh tunnel** to
`http://127.0.0.1:7420`. The worker does not launch or configure the tunnel.
It requests `/work/lease` with task `oeis-a085053`, validates the returned
half-open `[start,end)` bounds, and screens every integer against
`1 <= k <= min(n,4096)`. Primality screening uses a fast **25-prime wheel
prefilter** (mod-210 wheel for `2, 3, 5, 7` plus the remaining 21 primes through
`97`) ahead of deterministic seven-base Miller–Rabin (exact over `u64`); leases
that could overflow `n*k+1` are rejected. Odd n skip odd k,
whose values are even composites for n >= 2. Survivors are candidates,
not a claimed solution of the full predicate when n > 4096.

`lts-worker bench` runs the shared A085053 screening kernel locally without
contacting a hub:

```sh
lts-worker bench --json --start 60000000000 --count 100000 --k-max 512 --threads 8
```

It also accepts positional `[start] [count] [k_max]`. Passing `--json` emits a
structured 8-field JSON report (`mode`, `threads`, `start`, `count`, `k_max`,
`elapsed_ms`, `ints_per_sec`, `candidates`); omitting `--json` prints single-
and multi-thread timing summaries.

`lts-worker sextic` builds a packed open-addressed RAM table of sorted
triples in successive disjoint windows and searches for
`a^6+b^6+c^6+d^6+e^6=f^6`, with positive integers and `d<=e<f`.
Hash collisions are checked using exact u128 arithmetic, and all colliding
entries are retained. Bounds are limited to 40000. This is a restricted
window search, not exhaustive over all five-variable tuples. Only complete
windows below max-f are searched. Table construction is single-threaded; sextic query batches and lease
screening use the configured number of CPU threads.

Configuration via environment:

| Variable | Default | Meaning |
|---|---|---|
| `LTS_HUB` | `http://127.0.0.1:7420` | Loopback tunnel endpoint |
| `LTS_STATE` | `worker-state` | Persistent directory |
| `LTS_PEER` | `rust-worker` | Hub lease peer label |
| `LTS_HEARTBEAT` | 0 | Set to 1 on one process per machine to publish worker telemetry every 15 seconds |
| `LTS_THREADS` | all available CPUs | Lease threads, 1–256 |
| `LTS_HARD_TEMP_C` | `85` | Cross-OS hard thermal cap in °C (clamped `65..=95`); breaches pause work and emit a structured JSON alert |
| `LTS_AUTOTUNE` | 0 | Set to 1 to tune Linux CPU lease throughput under the thread ceiling |
| `LTS_SPAN` | 100000000 | Requested lease span |
| `LTS_RAM_MIB` | 512 | Maximum table bytes in MiB |
| `LTS_WINDOW` | 256 | Sextic triple window, 1–1023 or 2046 for mixed triples |
| `LTS_MIXED_OFFSET` | 0 | Mixed pair base offset: 0, or 1023 with window 2046 |
| `LTS_MAX_F` | 40000 | Sextic maximum f, 3–40000 |

With autotuning, a lease starts with up to two lanes. The worker measures
completed values over at least three chunks and two seconds before trying
one more lane. At 99.9% host CPU use the worker holds its lane count.
Below that target a probe must beat the old rate by more than 5% or half
the ideal percentage gain for one extra lane, whichever is smaller.
If CPU ticks are unavailable the rate test still applies. Missing temperature data or a reading at or above 70°C prevents
increases. A reading at or above 78°C, observed pressure or an increase in
the package throttle counter cuts the lane target in half. Reusing a cached
temperature sample cannot halve the target repeatedly. A new pressure event
or hardware throttle increase still triggers immediate backoff. The existing
thermal stop and memory checks take precedence. Inspect `governor.json`
in the state directory for the latest decision and rate. Rates refer to
bounded screening and do not establish verification or credit.

Each mode takes a process lock in its state directory. Lease cursors are
saved every 262144 integers; sextic cursors after each parallel f batch. Atomic synced
checkpoints allow replay after interruption; a sextic table is rebuilt on
restart. Do not change window/max-f/epoch bounds/mixed offset while reusing its state directory.
Events are synced to `events.jsonl` before advancing checkpoints, so replay
can duplicate events but does not silently lose a candidate.

Linux `/proc/meminfo` and `/proc/loadavg`, or macOS `vm_stat` and `sysctl
vm.loadavg`, supply pressure observations. Work pauses if available memory
falls below 512 MiB or one-minute load exceeds 140% of available CPU count.
A table needs another 25% of its size or 1 GiB of headroom, whichever is greater. Allocation is incremental. The table is dropped
on sustained memory pressure, preserving the current f for replay. Short thermal pauses can retain the table on Linux. These are
best-effort host observations, not a hard RSS/cgroup guarantee. Unknown
memory telemetry pauses work. Load averages can delay restart while old
load decays. CPU backoff checkpoints occur between bounded work chunks.

Events remain local: there is no `/hit` forwarding, site submission,
leaderboard credit claim, lease renewal, or completion API. The hub's
current lease API allocates ranges only. Lost HTTP responses can leave an
allocated range unknown to the worker; automatic lease POST retry is not
performed. Restarting after such an error can allocate a fresh range.

Disjoint 4 GiB tables (1023-wide):

```sh
# Linux/hub
LTS_STATE=worker-hub LTS_RAM_MIB=4096 LTS_WINDOW=1023 LTS_EPOCH_START=0 LTS_EPOCH_END=19 ./lts-worker sextic
# macOS
LTS_STATE=worker-mac LTS_RAM_MIB=4096 LTS_WINDOW=1023 LTS_EPOCH_START=20 LTS_EPOCH_END=38 ./lts-worker sextic
```

Epoch bounds are inclusive and part of the persisted configuration. Linux
and macOS builds use Cargo on the target OS.

Optional mixed search for hosts with at least 40 GiB available:

```sh
LTS_STATE=worker-mixed LTS_RAM_MIB=32768 LTS_WINDOW=2046 LTS_EPOCH_END=18 LTS_THREADS=2 ./lts-worker sextic
```

The 32 GiB table holds sorted triples spanning both halves of a pair of
adjacent 1023-wide windows. It skips triples entirely in either half, which
are already covered by the smaller workers. Use a separate state directory.
The mixed search is still restricted to these pairs of windows.

By default the pairs are `(0,1), (2,3), ...` of 1023-wide windows.
To give Jacob the complementary pairs `(1,2), (3,4), ...`, use a new
persistent directory and explicitly opt in:

```sh
LTS_STATE=worker-jacob-mixed-offset1023 LTS_RAM_MIB=32768 LTS_WINDOW=2046 LTS_MIXED_OFFSET=1023 LTS_EPOCH_START=0 LTS_EPOCH_END=18 LTS_THREADS=2 ./lts-worker sextic
```

The base is `epoch * 2046 + mixed_offset`; epoch 18 with offset 1023
covers values 37852 through 39897. Only triples crossing the midpoint
are stored, so these triples do not duplicate the default mixed pairs
or the individual-window search even though adjacent pair ranges overlap.
This does not guarantee distinct equality events across different partitions.
The offset is persisted in `sextic.json` and must match on resume. Older
checkpoints without the field mean offset zero and remain compatible.
Other nonzero offsets, malformed values, and offset 1023 with a non-mixed
window are rejected. Existing Onnig state should retain offset zero.


Pressure observations are cached for two seconds. Linux memory PSI full
avg10 above 2% and macOS kernel memory pressure levels above normal also
pause work. Query batches checkpoint only after all assigned f finish;
interrupted batches replay without skipping unfinished f.

Lease checkpoints batch 262144 integers to reduce synchronous disk writes.
A crash replays at most that batch; the 4096 primality witness bound is
unchanged. Each lane checks pressure every 256 screened integers.

### Cross-OS thermal cap, alerts, and multi-GPU telemetry

`LTS_HARD_TEMP_C` (default `85` °C, clamped `65..=95` °C) enforces a uniform
cross-OS thermal ceiling with hysteresis across a two-second sample cache:

- **Linux**: Reads CPU/package thermal zones and `coretemp`, `k10temp`,
  `zenpower`, and `cpu_thermal` hwmon sensors. Active thread budget scales down
  linearly from 70°C toward the pause threshold, pausing until temperatures cool
  below the hysteresis floor.
- **macOS**: Reads Darwin `com.apple.system.thermalpressurelevel` (with Intel
  `machdep.xcpm.cpu_thermal_level` fallback) and maps `OSThermalPressureLevel`
  tiers (`Heavy/Serious` → 82°C, `Trapping/Critical` → 95°C) onto the same
  `LTS_HARD_TEMP_C` policy.
- **Windows**: Falls back gracefully with a one-time notice when unprivileged
  ACPI thermal sensors are unavailable.

When a reading breaches `LTS_HARD_TEMP_C`, the worker pauses, sets
`thermal_hard_breach: true` in heartbeats, and emits a rate-limited (30s)
structured `thermal_alert` JSON record to `stderr` and to
`$LTS_STATE/thermal_alert.json` when `LTS_STATE` is configured.

For **multi-GPU telemetry** on Linux, heartbeats (and the standalone
`LTS_GPU_SAMPLE=/path/to/sample.json lts-worker gpu-sample` helper) parse
`/proc/<pid>/fdinfo` DRM usage stats for accessible Intel `i915` and `xe`
clients keyed by `(drm-driver, drm-pdev, drm-client-id)` so multiple PCI GPUs
never collide. Heartbeats publish per-device/engine utilization in
`gpu_engine_pct` (`driver/pdev/engine`), busiest-engine `gpu_pct`, and
`gpu_clients`.

### Optional shared Linux cooldown

Set the same absolute `LTS_THERMAL_STATE_DIR` for every CPU worker on one Linux
host, for example `LTS_THERMAL_STATE_DIR=/run/user/1000/lts-thermal`. The parent
directory must already exist on a local filesystem. Workers create the final
directory with mode 0700 if absent; an existing directory must be private and
owned by the worker user. Different hosts should use different directories.

Participating workers share one cooldown latch: any observed CPU/package reading
at or above 82°C pauses them, and a reading below 72°C clears the latch for all.
This prevents independent local hysteresis from leaving one worker paused while
another sustains a temperature between those thresholds. Reads retain the existing
two-second sample cache, so this is coordinated checkpoint backoff, not immediate
hardware thermal enforcement. Missing sensors preserve an existing shared latch.

A separate private `flock` file serializes updates; state replacement uses an
exclusive temporary file, data sync, atomic rename, and directory sync. Files
must be regular and owned by the current user with no group/other permissions;
symlink files and a symlink final directory are rejected. Do not replace the
directory or remove its lock file while workers run. Use a trusted parent path.
Errors retain the original local guard and report a one-time warning; lock
contention retries at the next sample. An unpublished hot observation is retained
for the next successful shared update. Leaving the variable unset preserves the
previous behavior, and macOS ignores it.

This option shares only the cooldown latch. Thread budgets, lane permits,
memory/load checks, and nonparticipating CPU/GPU processes remain independent;
it does not provide host-wide lane quotas or fair scheduling. Compilation only
was performed for this change; no workers were launched.

macOS telemetry first uses native `getloadavg`, `sysctlbyname`, and Mach
`host_statistics(HOST_VM_INFO)` with `getpagesize`, retaining command
fallbacks. Native free-page accounting includes speculative pages once.
These calls obey the process sandbox and cannot override denied kernel
access. If both load sources fail, or the memory-pressure level cannot be
read, a one-time warning identifies the degraded guard. Available-memory
and pmset thermal checks remain; failure of both memory-stat sources
continues to pause work. Native telemetry changes were compiled only.

### Adaptive CPU use on a Mac

Set `LTS_MAC_ADAPTIVE=1` to sample Mach CPU ticks at the existing pressure
check interval. Start with one lane, then add one at a time below 99.9%
host CPU use up to the `LTS_THREADS` and hardware limits. Under high load
and at least 99.9% measured utilization, shed a lane or pause if already
down to one. Load average alone can stay elevated with idle CPU capacity.
Missing tick samples fall back to the existing load check. The memory and
thermal checks always apply. This option does not affect Linux.

For an independent numerical lease alongside a sextic worker, use
`LTS_STATE=runs/mac-lease-worker` and keep that directory between launches.
Use a single lease process per state directory. The visualizer can read
this checkpoint through a link from `runs/mac-worker/lease.json`. Link
the corresponding lock file too so an accidental second start cannot
open the same checkpoint under a separate lock.
