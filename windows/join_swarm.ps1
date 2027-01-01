<#
.SYNOPSIS
  LeftAFewThingsOut — One-Click Windows DirectX GPU + CPU + RAM + NVMe + Iroh Swarm Client!
  Connects any Windows 10/11 PC (NVIDIA / AMD / Intel DirectX GPU) to the encrypted Iroh P2P QUIC swarm.

.DESCRIPTION
  1. Downloads official n0-computer Iroh `dumbpipe v0.40.4` & `sendme v0.37.3` for Windows x86_64.
  2. Connects over encrypted Iroh QUIC to the shared Cluster Hub (127.0.0.1:7420).
  3. Compiles (auto-installing WinLibs MinGW if no C++ compiler is found) and launches:
       - DirectX Compute Shader GPU Hunter (`hunter_dx_gpu.exe`, D3D11/DX12 compatible, 20B+ disjoint!)
       - Windows RAM + NVMe-mmapped 137.4B Prime & MITM Hunter (`hunter_win_ram_nvme.exe`, BelowNormal!)
  4. Streams live hardware heartbeats & forwards any verified `HIT_CONFIRMED` straight over Iroh QUIC.

  ATTRIBUTION NOTE: For now, accepted proof credit from the shared Iroh mesh appears under @faddat
  on Left to Solve.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\join_swarm.ps1 -Ticket "endpoint..."
#>
param(
    [string]$Ticket = "endpointadevan3tl2ahdijruu7q53fjjqp2ngohyyor6b2c47jx76yfenyy2baaenuhi5dqom5c6l3von3tcljrfzzgk3dbpexg4mbonfzg62bonruw42zof4aqbqficllkpjydaeambkas46t2oaybadfzhbrv4krqc",
    [int]$LocalPort = 7420,
    [string]$WorkDir = "$env:USERPROFILE\leftafewthingsout_win",
    [switch]$SkipCpuRam
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$BinDir = Join-Path $WorkDir "bin"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$env:PATH = "$BinDir;$env:PATH"

Write-Host "=================================================================" -ForegroundColor Cyan
Write-Host "  leftafewthingsout — Windows DirectX GPU + RAM + NVMe + Iroh" -ForegroundColor Cyan
Write-Host "  Note: Shared mesh credit currently appears under @faddat." -ForegroundColor Yellow
Write-Host "=================================================================" -ForegroundColor Cyan

# 1. Detect Hardware
$gpus = Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name
$cpuCores = (Get-CimInstance Win32_Processor | Measure-Object -Property NumberOfLogicalProcessors -Sum).Sum
$ramGiB = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
$hostName = $env:COMPUTERNAME
Write-Host "[HW] Host=$hostName | LogicalCPUs=$cpuCores | RAM=${ramGiB} GiB | GPUs=$($gpus -join ', ')" -ForegroundColor Green

# 2. Download Iroh dumbpipe v0.40.4 + sendme v0.37.3 (Windows x86_64)
$dumbpipeExe = Join-Path $BinDir "dumbpipe.exe"
$sendmeExe   = Join-Path $BinDir "sendme.exe"
if (-not (Test-Path $dumbpipeExe)) {
    Write-Host "[IROH] Downloading & SHA-256 verifying dumbpipe v0.40.4 (Windows x86_64)..."
    $zip = Join-Path $WorkDir "dumbpipe.zip"
    Invoke-WebRequest -Uri "https://github.com/n0-computer/dumbpipe/releases/download/v0.40.4/dumbpipe-v0.40.4-windows-x86_64.zip" -OutFile $zip
    $expectedSha = "AEE3D236629C7D6858A41880B82E840A374AD69080ADC004EF94834114F5A10A"
    $actualSha = (Get-FileHash -Path $zip -Algorithm SHA256).Hash.ToUpper()
    if ($actualSha -ne $expectedSha) {
        Remove-Item $zip -Force -ErrorAction SilentlyContinue
        throw "[SECURITY ABORT] SHA-256 mismatch for dumbpipe-v0.40.4-windows-x86_64.zip ($actualSha != $expectedSha)"
    }
    Expand-Archive -Path $zip -DestinationPath $BinDir -Force
    Remove-Item $zip -Force
}
if (-not (Test-Path $sendmeExe)) {
    Write-Host "[IROH] Downloading sendme v0.37.3 (Windows x86_64)..."
    $zip = Join-Path $WorkDir "sendme.zip"
    Invoke-WebRequest -Uri "https://github.com/n0-computer/sendme/releases/download/v0.37.3/sendme-v0.37.3-windows-x86_64.zip" -OutFile $zip
    Expand-Archive -Path $zip -DestinationPath $BinDir -Force
    Remove-Item $zip -Force
}
& $dumbpipeExe --version
& $sendmeExe --version

# 3. Get Iroh Hub Ticket (parameter or saved file or interactive prompt)
$ticketFile = Join-Path $WorkDir "hub_ticket.txt"
if ([string]::IsNullOrWhiteSpace($Ticket) -and (Test-Path $ticketFile)) {
    $Ticket = (Get-Content $ticketFile -Raw).Trim()
}
if ([string]::IsNullOrWhiteSpace($Ticket)) {
    $Ticket = (Read-Host "Paste your private Iroh Hub Ticket (starts with endpoint...)").Trim()
}
if (-not [string]::IsNullOrWhiteSpace($Ticket)) {
    Set-Content -Path $ticketFile -Value $Ticket -NoNewline
}

# 4. Connect Iroh QUIC tunnel in background
if (-not [string]::IsNullOrWhiteSpace($Ticket)) {
    Write-Host "[IROH] Starting encrypted QUIC tunnel on 127.0.0.1:$LocalPort..." -ForegroundColor Cyan
    $irohProc = Start-Process -FilePath $dumbpipeExe -ArgumentList @("connect-tcp", "--addr", "127.0.0.1:$LocalPort", $Ticket) -PassThru -WindowStyle Hidden
    Start-Sleep -Seconds 3
}

# 5. Download latest C++ Windows GPU (Native 64-bit OpenCL.dll + DirectX fallback) & RAM/NVMe sources
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$clSrc  = Join-Path $scriptDir "hunter_win_gpu_fast.cpp"
$dxSrc  = Join-Path $scriptDir "hunter_dx_gpu.cpp"
$ramSrc = Join-Path $scriptDir "hunter_win_ram_nvme.cpp"
if (-not (Test-Path $clSrc)) {
    $clSrc = Join-Path $WorkDir "hunter_win_gpu_fast.cpp"
    Invoke-WebRequest -Uri "https://raw.githubusercontent.com/faddat/leftafewthingsout/main/windows/hunter_win_gpu_fast.cpp" -OutFile $clSrc
}
if (-not (Test-Path $dxSrc)) {
    $dxSrc = Join-Path $WorkDir "hunter_dx_gpu.cpp"
    Invoke-WebRequest -Uri "https://raw.githubusercontent.com/faddat/leftafewthingsout/main/windows/hunter_dx_gpu.cpp" -OutFile $dxSrc
}
if (-not (Test-Path $ramSrc)) {
    $ramSrc = Join-Path $WorkDir "hunter_win_ram_nvme.cpp"
    Invoke-WebRequest -Uri "https://raw.githubusercontent.com/faddat/leftafewthingsout/main/windows/hunter_win_ram_nvme.cpp" -OutFile $ramSrc
}

# 6. Locate or install lightweight C++ compiler (g++ via WinLibs or clang++ or MSVC cl.exe)
$gpp = Get-Command g++ -ErrorAction SilentlyContinue
if (-not $gpp) {
    $winlibsBin = Get-ChildItem -Path "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\BrechtSanders.WinLibs*" -Recurse -Filter "g++.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($winlibsBin) {
        $env:PATH = "$($winlibsBin.DirectoryName);$env:PATH"
        $gpp = Get-Command g++ -ErrorAction SilentlyContinue
    }
}
if (-not $gpp) {
    Write-Host "[BUILD] No g++ found — installing portable WinLibs MinGW-w64 via winget (one-time, ~150MB)..." -ForegroundColor Yellow
    winget install -e --id BrechtSanders.WinLibs.POSIX.UCRT --accept-source-agreements --accept-package-agreements --silent
    $winlibsBin = Get-ChildItem -Path "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\BrechtSanders.WinLibs*" -Recurse -Filter "g++.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($winlibsBin) {
        $env:PATH = "$($winlibsBin.DirectoryName);$env:PATH"
        $gpp = Get-Command g++ -ErrorAction SilentlyContinue
    }
}

$clExe  = Join-Path $BinDir "hunter_win_gpu_fast.exe"
$dxExe  = Join-Path $BinDir "hunter_dx_gpu.exe"
$ramExe = Join-Path $BinDir "hunter_win_ram_nvme.exe"
$dxLog  = Join-Path $WorkDir "dx_gpu_hits.log"
$ramLog = Join-Path $WorkDir "win_ram_nvme_hits.log"

if ($gpp) {
    Write-Host "[BUILD] Compiling Native 64-bit GPU Hunter (OpenCL.dll — max RTX/Radeon/Arc throughput)..." -ForegroundColor Green
    & g++ -O3 -std=c++17 $clSrc -o $clExe
    Write-Host "[BUILD] Compiling DirectX DirectCompute GPU Hunter (D3D11/DX12 fallback)..." -ForegroundColor Green
    & g++ -O3 -std=c++17 $dxSrc -ld3d11 -ldxgi -ld3dcompiler -o $dxExe
    Write-Host "[BUILD] Compiling Windows RAM + 8 GiB NVMe-mmapped Prime/MITM Hunter..." -ForegroundColor Green
    & g++ -O3 -std=c++17 -pthread $ramSrc -o $ramExe
} else {
    Write-Warning "g++ not on PATH yet — open a new PowerShell window after winget finishes and re-run join_swarm.ps1!"
}

# 7. Launch fastest available Windows GPU Hunter (Native 64-bit OpenCL.dll -> DirectX automatic fallback)
$gpuStarted = $false
if (Test-Path $clExe) {
    Write-Host "[RUN] Trying Native 64-bit OpenCL.dll GPU Hunter (256K threads/dispatch) -> $dxLog" -ForegroundColor Green
    $pCl = Start-Process -FilePath $clExe -ArgumentList @("20000000001", "20000000000") -RedirectStandardOutput $dxLog -RedirectStandardError (Join-Path $WorkDir "dx_gpu_err.log") -PassThru -WindowStyle Hidden
    Start-Sleep -Seconds 3
    if (-not $pCl.HasExited) {
        $gpuStarted = $true
        Write-Host "[GPU] Native 64-bit GPU Hunter ACTIVE (PID=$($pCl.Id))!" -ForegroundColor Green
    } else {
        Write-Host "[GPU] OpenCL.dll unavailable (exit=$($pCl.ExitCode)) — falling back seamlessly to DirectX Compute!" -ForegroundColor Yellow
    }
}
if ((-not $gpuStarted) -and (Test-Path $dxExe)) {
    Write-Host "[RUN] Launching DirectX DirectCompute GPU Hunter -> $dxLog" -ForegroundColor Green
    Start-Process -FilePath $dxExe -ArgumentList @("2000000001", "20000000000") -RedirectStandardOutput $dxLog -RedirectStandardError (Join-Path $WorkDir "dx_gpu_err.log") -WindowStyle Hidden
}
if ((-not $SkipCpuRam) -and (Test-Path $ramExe)) {
    $threads = [math]::Max(1, $cpuCores - 2)
    $nvmeFile = Join-Path $WorkDir "win_primes_8G.bin"
    Write-Host "[RUN] Launching Windows CPU ($threads threads) + RAM + 8 GiB NVMe Hunter -> $ramLog" -ForegroundColor Green
    Start-Process -FilePath $ramExe -ArgumentList @("$threads", "20000", $nvmeFile) -RedirectStandardOutput $ramLog -RedirectStandardError (Join-Path $WorkDir "win_ram_err.log") -WindowStyle Hidden
}

# 8. Continuous Iroh Swarm Heartbeat + Verified Hit Forwarder Loop
Write-Host "[SWARM] Connected! Streaming heartbeats & HIT_CONFIRMED alerts over Iroh QUIC every 30s (Ctrl+C to stop monitor; hunters keep running)..." -ForegroundColor Cyan
$seenHits = @{}
while ($true) {
    $dxTail  = if (Test-Path $dxLog)  { (Get-Content $dxLog  -Tail 1 -ErrorAction SilentlyContinue) } else { "" }
    $ramTail = if (Test-Path $ramLog) { (Get-Content $ramLog -Tail 1 -ErrorAction SilentlyContinue) } else { "" }

    # Forward any HIT_CONFIRMED lines over Iroh QUIC immediately!
    foreach ($lf in @($dxLog, $ramLog)) {
        if (Test-Path $lf) {
            Select-String -Path $lf -Pattern "HIT_CONFIRMED" -ErrorAction SilentlyContinue | ForEach-Object {
                $line = $_.Line
                if (-not $seenHits.ContainsKey($line)) {
                    $seenHits[$line] = $true
                    Write-Host "[HIT!] Forwarding over Iroh QUIC: $line" -ForegroundColor Magenta
                    $hitBody = @{ peer = "win-$hostName"; hit = $line } | ConvertTo-Json
                    try { Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$LocalPort/hit" -ContentType "application/json" -Body $hitBody -TimeoutSec 5 | Out-Null } catch {}
                }
            }
        }
    }

    # Send Heartbeat over Iroh QUIC
    if (-not [string]::IsNullOrWhiteSpace($Ticket)) {
        $hb = @{
            peer = "win-$hostName"
            os = "windows"
            cpu_cores = $cpuCores
            ram_gib = $ramGiB
            gpu = ($gpus -join ", ")
            dx_gpu = "$dxTail"
            ram_nvme = "$ramTail"
        } | ConvertTo-Json
        try {
            $resp = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$LocalPort/heartbeat" -ContentType "application/json" -Body $hb -TimeoutSec 5
            Write-Host "[$(Get-Date -Format 'HH:mm:ss')] Iroh Heartbeat OK (peers=$($resp.peers_online)) | GPU: $dxTail | RAM/NVMe: $ramTail"
        } catch {
            Write-Host "[$(Get-Date -Format 'HH:mm:ss')] Waiting for Iroh Hub on 127.0.0.1:$LocalPort... | GPU: $dxTail" -ForegroundColor Yellow
        }
    }
    Start-Sleep -Seconds 30
}
