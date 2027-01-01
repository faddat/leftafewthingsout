# Windows DirectX GPU + CPU + RAM + NVMe + Iroh Swarm Client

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
3. **Compiles & launches [`hunter_dx_gpu.cpp`](./hunter_dx_gpu.cpp) (Native DirectX DirectCompute CS 5.0 GPU Shader):**
   - Uses only built-in Windows DirectX DLLs (`d3d11.dll`, `dxgi.dll`, `d3dcompiler_47.dll`) — automatically selects your highest-VRAM hardware GPU (NVIDIA RTX, AMD Radeon, or Intel Arc/UHD).
   - Runs disjoint `2B+` (`oeis-a000215`, 40 pts) & `20B+` (`oeis-a085053`, 32 pts) GPU sweeps with exact CPU verification before logging `HIT_CONFIRMED`.
4. **Compiles & launches [`hunter_win_ram_nvme.cpp`](./hunter_win_ram_nvme.cpp) (Windows CPU + RAM + NVMe Engine):**
   - Builds an **`8 GiB` Windows `CreateFileMapping` NVMe-mmapped prime bitset up to `137.4 BILLION`** (disjoint `oeis-a077028` sweep, 33 pts) + auto-sized **RAM Meet-in-the-Middle Euler Sextic (`74` pts, disjoint `start_f = 20000`)** capped safely at `<= 45%` of available RAM and `BelowNormal` priority (`cores - 2` threads -> zero lag, zero OOM!).
5. **Streams live heartbeats & forwards any `HIT_CONFIRMED` witness** straight over Iroh QUIC to the hub for immediate Lean 4 formalization & submission.
