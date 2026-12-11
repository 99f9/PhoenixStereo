<#
.SYNOPSIS
    Installer & uninstaller for Discord Phoenix Stereo Enabler (by 99f9 - https://github.com/99f9).

.DESCRIPTION
    Installs phoenix-stereo.exe and phoenix_stereo_hook.dll into %LocalAppData%\PhoenixStereo,
    registers silent auto-start at Windows login (zero console window, zero Discord file patching),
    and starts the background watcher immediately so Discord Phoenix automatically gets 510 kbps
    2-channel stereo audio + the Tokyo Night overlay UI whenever it opens.

.EXAMPLE
    .\install.ps1
    Installs (building from source if needed), enables auto-start, and starts silently.

.EXAMPLE
    .\install.ps1 -Status
    Shows installation, startup registration, and running process status.

.EXAMPLE
    .\install.ps1 -Uninstall
    Stops the watcher, removes auto-start, and cleans up installed files.
#>
[CmdletBinding()]
param(
    [switch]$Uninstall,
    [switch]$Status,
    [switch]$NoAutoStart,
    [switch]$ForceBuild,
    [switch]$RestartDiscord,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "PhoenixStereo")
)

$ErrorActionPreference = "Stop"

$RunRegPath   = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$RunValueName = "DiscordPhoenixStereo"
$ExeName      = "phoenix-stereo.exe"
$DllName      = "phoenix_stereo_hook.dll"
$ScriptDir    = Split-Path -Parent $MyInvocation.MyCommand.Path

function Write-Banner {
    Write-Host ""
    Write-Host "  ==========================================================" -ForegroundColor Cyan
    Write-Host "   Discord Phoenix Stereo Enabler  |  Installer" -ForegroundColor White
    Write-Host "   510 kbps True Stereo + dB Booster + Tokyo Night Overlay" -ForegroundColor DarkGray
    Write-Host "   Credits: 99f9 (https://github.com/99f9)" -ForegroundColor Magenta
    Write-Host "  ==========================================================" -ForegroundColor Cyan
    Write-Host ""
}

function Write-Step([string]$msg) { Write-Host "  [*] $msg" -ForegroundColor Cyan }
function Write-Ok([string]$msg)   { Write-Host "  [+] $msg" -ForegroundColor Green }
function Write-Warn([string]$msg) { Write-Host "  [!] $msg" -ForegroundColor Yellow }
function Write-Err([string]$msg)  { Write-Host "  [x] $msg" -ForegroundColor Red }

function Get-PhoenixProcesses {
    Get-Process -Name "Discord", "DiscordPTB", "DiscordCanary" -ErrorAction SilentlyContinue | Where-Object {
        try {
            $p = $_.Path
            if (-not $p) { return $false }
            $dir = Split-Path -Parent $p
            (Test-Path (Join-Path $dir "discord_media_core.dll")) -or
            (Test-Path (Join-Path $dir "Discord Phoenix Crash Handler.exe")) -or
            (Test-Path (Join-Path $dir "discord_media.exe"))
        } catch { $false }
    }
}

function Stop-Watcher {
    $procs = Get-Process -Name "phoenix-stereo" -ErrorAction SilentlyContinue
    if ($procs) {
        Write-Step "Stopping running phoenix-stereo background watcher..."
        $procs | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 350
    }
}

function Show-Status {
    Write-Banner
    $exePath = Join-Path $InstallDir $ExeName
    $dllPath = Join-Path $InstallDir $DllName
    $installed = (Test-Path $exePath) -and (Test-Path $dllPath)

    $regVal = $null
    try {
        $regVal = (Get-ItemProperty -Path $RunRegPath -Name $RunValueName -ErrorAction Stop).$RunValueName
    } catch { }

    $watcher = Get-Process -Name "phoenix-stereo" -ErrorAction SilentlyContinue
    $phoenix = Get-PhoenixProcesses

    Write-Host "  Install folder : $InstallDir"
    Write-Host ("  Installed      : " + $(if ($installed) { "YES" } else { "NO" })) -ForegroundColor $(if ($installed) { "Green" } else { "Yellow" })
    Write-Host ("  Auto-start     : " + $(if ($regVal) { "ENABLED ($regVal)" } else { "DISABLED" })) -ForegroundColor $(if ($regVal) { "Green" } else { "Yellow" })
    Write-Host ("  Watcher active : " + $(if ($watcher) { "RUNNING (PID $(($watcher.Id) -join ', '))" } else { "NOT RUNNING" })) -ForegroundColor $(if ($watcher) { "Green" } else { "Yellow" })
    Write-Host ("  Discord Phoenix: " + $(if ($phoenix) { "RUNNING (PID $(($phoenix.Id) -join ', '))" } else { "NOT RUNNING" })) -ForegroundColor $(if ($phoenix) { "Cyan" } else { "DarkGray" })
    Write-Host ""
}

function Invoke-Uninstall {
    Write-Banner
    Stop-Watcher

    try {
        if (Get-ItemProperty -Path $RunRegPath -Name $RunValueName -ErrorAction SilentlyContinue) {
            Remove-ItemProperty -Path $RunRegPath -Name $RunValueName -Force
            Write-Ok "Removed Windows auto-start entry ($RunValueName)."
        } else {
            Write-Step "Auto-start entry was not present."
        }
    } catch {
        Write-Warn "Could not remove registry entry: $($_.Exception.Message)"
    }

    if (Test-Path $InstallDir) {
        try {
            Remove-Item -Path $InstallDir -Recurse -Force -ErrorAction Stop
            Write-Ok "Removed $InstallDir."
        } catch {
            Write-Warn "Some files in $InstallDir are locked (Discord Phoenix likely has $DllName loaded)."
            Write-Warn "Close Discord Phoenix and re-run: .\install.ps1 -Uninstall"
        }
    } else {
        Write-Step "Install directory does not exist ($InstallDir)."
    }

    Write-Host ""
    Write-Ok "Uninstall complete."
    Write-Host ""
}

function Find-SourceBinaries {
    $candidates = @(
        $ScriptDir,
        (Join-Path $ScriptDir "target\release"),
        (Join-Path $ScriptDir "dist")
    )
    $found = @()
    foreach ($dir in $candidates) {
        $e = Join-Path $dir $ExeName
        $d = Join-Path $dir $DllName
        if ((Test-Path $e) -and (Test-Path $d)) {
            $ts = (Get-Item $d).LastWriteTimeUtc
            $found += [PSCustomObject]@{ Dir = $dir; Exe = $e; Dll = $d; Time = $ts }
        }
    }
    if ($found.Count -eq 0) { return $null }
    return ($found | Sort-Object -Property Time -Descending | Select-Object -First 1)
}

# --- Dispatch ---
if ($Status) {
    Show-Status
    exit 0
}
if ($Uninstall) {
    Invoke-Uninstall
    exit 0
}

Write-Banner

# 1. Locate or build release binaries
$bins = $null
if (-not $ForceBuild) {
    $bins = Find-SourceBinaries
}

if (-not $bins) {
    $cargoToml = Join-Path $ScriptDir "Cargo.toml"
    if (-not (Test-Path $cargoToml)) {
        Write-Err "Prebuilt binaries not found and Cargo.toml is missing in $ScriptDir."
        Write-Err "Download the release zip or run install.ps1 from the repository root."
        exit 1
    }
    $cargoCmd = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargoCmd) {
        Write-Err "Rust toolchain (cargo) is required to build from source: https://rustup.rs"
        exit 1
    }
    Write-Step "Building optimized release binaries with cargo..."
    Push-Location $ScriptDir
    try {
        & cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            Write-Err "cargo build failed (exit code $LASTEXITCODE)."
            exit $LASTEXITCODE
        }
    } finally {
        Pop-Location
    }
    $bins = Find-SourceBinaries
    if (-not $bins) {
        Write-Err "Build completed but binaries were not found in target\release."
        exit 1
    }
    Write-Ok "Build succeeded."
} else {
    Write-Ok "Using binaries from: $($bins.Dir)"
}

# 2. Stop previous background watcher
Stop-Watcher

# 3. Install binaries (preserving existing phoenix_stereo.ini)
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$destExe = Join-Path $InstallDir $ExeName
$destDll = Join-Path $InstallDir $DllName

$copied = $false
try {
    Copy-Item -Path $bins.Exe -Destination $destExe -Force -ErrorAction Stop
    Copy-Item -Path $bins.Dll -Destination $destDll -Force -ErrorAction Stop
    $copied = $true
} catch {
    $phoenixProcs = Get-PhoenixProcesses
    if ($phoenixProcs) {
        Write-Warn "Discord Phoenix currently has the previous $DllName loaded."
        $shouldRestart = $RestartDiscord.IsPresent
        if (-not $shouldRestart) {
            $ans = Read-Host "  Close & restart Discord Phoenix now to finish updating? [Y/n]"
            $shouldRestart = ($ans -eq "" -or $ans -match "^[Yy]")
        }
        if ($shouldRestart) {
            $phoenixExePath = ($phoenixProcs | Select-Object -First 1).Path
            Write-Step "Restarting Discord Phoenix..."
            $phoenixProcs | Stop-Process -Force -ErrorAction SilentlyContinue
            Get-Process -Name "discord_media" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 900
            Copy-Item -Path $bins.Exe -Destination $destExe -Force -ErrorAction Stop
            Copy-Item -Path $bins.Dll -Destination $destDll -Force -ErrorAction Stop
            $copied = $true
            if ($phoenixExePath -and (Test-Path $phoenixExePath)) {
                Start-Process -FilePath $phoenixExePath
                Write-Ok "Relaunched Discord Phoenix."
            }
        }
    }
    if (-not $copied) {
        Write-Err "Failed to copy binaries to ${InstallDir}: $($_.Exception.Message)"
        Write-Warn "Close Discord Phoenix and re-run .\install.ps1"
        exit 1
    }
}
Write-Ok "Installed to $InstallDir"

$srcUpdater = Join-Path $ScriptDir "update.ps1"
if (Test-Path $srcUpdater) {
    $destUpdater = Join-Path $InstallDir "update.ps1"
    if ($srcUpdater -ne $destUpdater) {
        Copy-Item -Path $srcUpdater -Destination $destUpdater -Force -ErrorAction SilentlyContinue
    }
}

# 4. Register silent auto-start with Windows
if (-not $NoAutoStart) {
    Set-ItemProperty -Path $RunRegPath -Name $RunValueName -Value "`"$destExe`""
    Write-Ok "Registered silent auto-start (HKCU\...\Run\$RunValueName)."
} else {
    Write-Step "Skipped auto-start registration (-NoAutoStart)."
}

# 5. Start silent background watcher immediately (no console window)
Start-Process -FilePath $destExe -WorkingDirectory $InstallDir
Start-Sleep -Milliseconds 400
Write-Ok "Started background watcher silently (no console window)."

Write-Host ""
Write-Host "  Ready!" -ForegroundColor Green
Write-Host "  - Phoenix Stereo now starts automatically with Windows and attaches to Discord Phoenix." -ForegroundColor Gray
Write-Host "  - Look for the Tokyo Night pill at the bottom-left of Discord Phoenix." -ForegroundColor Gray
Write-Host "  - Press Alt+Shift+S anytime to hide/show the overlay." -ForegroundColor Gray
Write-Host "  - Rejoin your voice channel once if you were already in a call." -ForegroundColor Gray
Write-Host ""

pause