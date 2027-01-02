> **DEPRECATED / ARCHIVED — Historical Launcher Only**
>
> This standalone Windows PowerShell + C++ swarm launcher is retired and no longer receives feature development.
> - **Canonical Windows desktop & terminal app (native Rust + wgpu GPU + CPU hunters + BYO-LLM prover):** [`tauri/`](../tauri/README.md)
> - **Canonical embedded Iroh QUIC mesh crate:** [`tauri/crates/iroh-mesh/`](../tauri/crates/iroh-mesh/README.md)
> - **Canonical public contributor Iroh gateway:** [`public-iroh-rs/`](../public-iroh-rs/README.md)
> - **Workspace quickstart:** [`README.md`](../README.md)
>
> Do not add new features here; direct all Windows client and mesh changes to `tauri/` and `public-iroh-rs/`.

# Windows DirectX GPU + CPU + RAM + NVMe + Iroh Swarm Client [Deprecated]

Connect any Windows 10/11 PC (**NVIDIA, AMD, or Intel DirectX 11/12 GPU** — zero CUDA or Visual Studio required!) to the encrypted **Iroh P2P QUIC swarm** in one PowerShell command.

> **Attribution / Credit Notice:** For now, accepted proof credit from the shared Iroh mesh appears under **`@faddat`** on Left to Solve.

## One-Command Windows Quickstart (PowerShell)

Open **PowerShell** on your Windows PC (e.g. `192.168.18.233`) and run:

```powershell
mkdir "$HOME\leftafewthingsout_win" -Force | Out-Null
Invoke-WebRequest "https://raw.githubusercontent.com/faddat/leftafewthingsout/main/windows/join_swarm.ps1" -OutFile "$HOME\leftafewthingsout_win\join_swarm.ps1"
powershell -ExecutionPolicy Bypass -File "$HOME\leftafewthingsout_win\join_swarm.ps1" -Ticket "<PASTE_YOUR_PRIVATE_IROH_HUB_TICKET>"
```

## What `join_swarm.ps1` Automatically Does
1. **Downloads Iroh (`dumbpipe v0.40.4` + `sendme v0.37.3`)** for Windows `x86_64` and opens an encrypted NAT-traversing QUIC tunnel to the Cluster Hub (`127.0.0.1:7420`).
2. **Auto-installs lightweight WinLibs MinGW-w64 (`g++`)** via `winget` only if no C++ compiler is already on `PATH`.
3. **Compiles & launches the fastest available Windows GPU Compute Engine automatically:**
   - **Priority 1 — [`hunter_win_gpu_fast.cpp`](./hunter_win_gpu_fast.cpp) (Native 64-bit `OpenCL.dll`, 256K threads/dispatch):** Dynamically loads Windows' built-in GPU driver `OpenCL.dll` (zero SDK needed!) for **5×–10× faster native 64-bit integer ALU throughput** on NVIDIA RTX/GTX, AMD Radeon, and Intel Arc/UHD at disjoint `20B+` ranges!
   - **Priority 2 (Automatic Fallback) — [`hunter_dx_gpu.cpp`](./hunter_dx_gpu.cpp) (Native DirectX DirectCompute CS 5.0):** Uses only built-in Windows DirectX DLLs (`d3d11.dll`, `dxgi.dll`, `d3dcompiler_47.dll`) so 100% of Windows GPUs run at full speed even without OpenCL.
4. **Compiles & launches [`hunter_win_ram_nvme.cpp`](./hunter_win_ram_nvme.cpp) (Windows CPU + RAM + NVMe Engine):**
   - Builds an **`8 GiB` Windows `CreateFileMapping` NVMe-mmapped prime bitset up to `137.4 BILLION`** (disjoint `oeis-a077028` sweep, 33 pts) + auto-sized **RAM Meet-in-the-Middle Euler Sextic (`74` pts, disjoint `start_f = 20000`)** capped safely at `<= 45%` of available RAM and `BelowNormal` priority (`cores - 2` threads -> zero lag, zero OOM!).
5. **Streams live heartbeats & forwards any `HIT_CONFIRMED` witness** straight over Iroh QUIC to the hub for immediate Lean 4 formalization & submission.
