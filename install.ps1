<#
.SYNOPSIS
    Installer & uninstaller for Discord Phoenix Stereo Enabler (by 99f9 - https://github.com/99f9).

.DESCRIPTION
    Detects Discord Phoenix builds installed on this PC (Stable, Canary, PTB, Legacy Beta),
    lets you choose which build(s) to target (or All), installs phoenix-stereo.exe and
    phoenix_stereo_hook.dll into %LocalAppData%\PhoenixStereo, registers silent auto-start
    at Windows login (zero console window, zero Discord file patching), and starts the
    background watcher immediately.

.EXAMPLE
    .\install.ps1
    Scans installed Phoenix builds, prompts which build(s) to target, installs, and starts silently.

.EXAMPLE
    .\install.ps1 -Channels canary
    Installs non-interactively targeting only Discord Canary Phoenix (or e.g. "stable,canary" / "all").

.EXAMPLE
    .\install.ps1 -Status
    Shows installation, target build selection, startup registration, and detected Phoenix builds.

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
    [switch]$NoPause,
    [string]$Channels = "",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "PhoenixStereo")
)

$ErrorActionPreference = "Stop"

$RunRegPath   = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$RunValueName = "DiscordPhoenixStereo"
$ExeName      = "phoenix-stereo.exe"
$DllName      = "phoenix_stereo_hook.dll"
$ChannelsFile = "phoenix_stereo_channels.txt"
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
            ($p -match "\\phoenix-") -or
            (Test-Path (Join-Path $dir "discord_media_core.dll")) -or
            (Test-Path (Join-Path $dir "Discord Phoenix Crash Handler.exe")) -or
            (Test-Path (Join-Path $dir "discord_media.exe"))
        } catch { $false }
    }
}

function Find-InstalledPhoenixBuilds {
    $running = @(Get-PhoenixProcesses)
    $builds  = @()

    $officialSpecs = @(
        @{ Id = "stable"; Label = "Discord Stable Phoenix"; Dir = "Discord";       Exe = "Discord.exe" },
        @{ Id = "canary"; Label = "Discord Canary Phoenix"; Dir = "DiscordCanary"; Exe = "DiscordCanary.exe" },
        @{ Id = "ptb";    Label = "Discord PTB Phoenix";    Dir = "DiscordPTB";    Exe = "DiscordPTB.exe" }
    )

    foreach ($spec in $officialSpecs) {
        $root = Join-Path $env:LOCALAPPDATA $spec.Dir
        if (-not (Test-Path $root)) { continue }
        $phoenixDirs = Get-ChildItem -Path $root -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -like "phoenix-*" } |
            Sort-Object -Property {
                if ($_.Name -match "^phoenix-(\d+(?:\.\d+)*)") {
                    try { [version]$Matches[1] } catch { [version]"0.0" }
                } else { [version]"0.0" }
            } -Descending
        foreach ($d in $phoenixDirs) {
            $exePath = Join-Path $d.FullName $spec.Exe
            if (Test-Path $exePath) {
                $prefix = (Join-Path $root "phoenix-").ToLowerInvariant()
                $matched = @($running | Where-Object {
                    $_.Path -and $_.Path.ToLowerInvariant().StartsWith($prefix) -and
                    ([System.IO.Path]::GetFileName($_.Path) -ieq $spec.Exe)
                })
                $builds += [PSCustomObject]@{
                    Id      = $spec.Id
                    Label   = $spec.Label
                    Version = $d.Name
                    ExePath = $exePath
                    Running = ($matched.Count -gt 0)
                    Pids    = ($matched | ForEach-Object { $_.Id })
                }
                break
            }
        }
    }

    $betaCandidates = @(
        (Join-Path $env:LOCALAPPDATA "DiscordPhoenix\app\Discord.exe"),
        (Join-Path $env:LOCALAPPDATA "DiscordPhoenix\Discord.exe"),
        (Join-Path $ScriptDir "app\Discord.exe")
    )
    foreach ($bp in $betaCandidates) {
        if (Test-Path $bp) {
            $matched = @($running | Where-Object { $_.Path -ieq $bp })
            $builds += [PSCustomObject]@{
                Id      = "beta"
                Label   = "Discord Phoenix Legacy Beta"
                Version = "beta"
                ExePath = $bp
                Running = ($matched.Count -gt 0)
                Pids    = ($matched | ForEach-Object { $_.Id })
            }
            break
        }
    }

    return $builds
}

function Normalize-ChannelsCsv([string]$raw) {
    if (-not $raw) { return "" }
    $set = New-Object System.Collections.Generic.List[string]
    foreach ($tok in ($raw -split "[,;\s]+")) {
        $t = $tok.Trim().ToLowerInvariant()
        if (-not $t) { continue }
        if ($t -eq "all" -or $t -eq "*") { return "all" }
        $mapped = switch ($t) {
            "stable"         { "stable" }
            "discord"        { "stable" }
            "canary"         { "canary" }
            "discordcanary"  { "canary" }
            "ptb"            { "ptb" }
            "discordptb"     { "ptb" }
            "beta"           { "beta" }
            "legacy"         { "beta" }
            "discordphoenix" { "beta" }
            default          { $null }
        }
        if ($mapped -and -not $set.Contains($mapped)) {
            $set.Add($mapped)
        }
    }
    if ($set.Count -eq 0) { return "" }
    if ($set.Count -eq 4) { return "all" }
    return ($set -join ",")
}

function Get-SavedChannels([string]$dir) {
    $cf = Join-Path $dir $ChannelsFile
    if (Test-Path $cf) {
        $v = Normalize-ChannelsCsv ((Get-Content -Path $cf -Raw -ErrorAction SilentlyContinue) -as [string])
        if ($v) { return $v }
    }
    try {
        $regVal = (Get-ItemProperty -Path $RunRegPath -Name $RunValueName -ErrorAction Stop).$RunValueName
        if ($regVal -match "--channels\s+([^\s`"']+)") {
            $v = Normalize-ChannelsCsv $Matches[1]
            if ($v) { return $v }
        } elseif ($regVal -match "--stable-only") {
            return "stable"
        } elseif ($regVal -match "--all-channels") {
            return "all"
        }
    } catch { }
    return ""
}

function Test-ChannelTargeted([string]$channelsCsv, [string]$buildId) {
    if (-not $channelsCsv -or $channelsCsv -eq "all") { return $true }
    return (($channelsCsv -split ",") -contains $buildId)
}

function Select-TargetChannels([object[]]$builds, [string]$cliChannels, [string]$existingChannels) {
    if ($cliChannels) {
        $norm = Normalize-ChannelsCsv $cliChannels
        if (-not $norm) {
            Write-Err "Invalid -Channels value '$cliChannels'. Use: stable, canary, ptb, beta, comma-separated list, or all."
            exit 1
        }
        Write-Ok "Target build(s) from -Channels: $norm"
        return $norm
    }

    Write-Host "  Detected Discord Phoenix builds on this PC:" -ForegroundColor White
    if ($builds.Count -gt 0) {
        for ($i = 0; $i -lt $builds.Count; $i++) {
            $b = $builds[$i]
            $num = $i + 1
            $tags = @()
            if ($b.Running) { $tags += "RUNNING" }
            if ($existingChannels -and (Test-ChannelTargeted $existingChannels $b.Id)) { $tags += "CURRENT" }
            $tagStr = if ($tags.Count -gt 0) { " [" + ($tags -join ", ") + "]" } else { "" }
            Write-Host ("    [{0}] {1,-28} ({2}){3}" -f $num, $b.Label, $b.Version, $tagStr) -ForegroundColor Cyan
        }
        Write-Host "    [A] All Discord Phoenix builds   (Stable / Canary / PTB / Beta)" -ForegroundColor Yellow
        Write-Host ""

        $defaultLabel = if ($existingChannels) { "keep '$existingChannels'" } else { "1 = $($builds[0].Label)" }
        while ($true) {
            $ans = (Read-Host "  Choose build(s) to target (e.g. 1, 1,2, or A for all) [Enter = $defaultLabel]").Trim()
            if ($ans -eq "") {
                if ($existingChannels) { return $existingChannels }
                return $builds[0].Id
            }
            if ($ans -match "^[Aa](ll)?$") {
                return "all"
            }
            $chosen = New-Object System.Collections.Generic.List[string]
            $valid  = $true
            foreach ($tok in ($ans -split "[,;\s]+")) {
                if (-not $tok) { continue }
                $idx = 0
                if ([int]::TryParse($tok, [ref]$idx) -and $idx -ge 1 -and $idx -le $builds.Count) {
                    $id = $builds[$idx - 1].Id
                    if (-not $chosen.Contains($id)) { $chosen.Add($id) }
                } else {
                    $mapped = Normalize-ChannelsCsv $tok
                    if ($mapped -eq "all") { return "all" }
                    elseif ($mapped) {
                        foreach ($m in ($mapped -split ",")) {
                            if (-not $chosen.Contains($m)) { $chosen.Add($m) }
                        }
                    } else {
                        $valid = $false
                        break
                    }
                }
            }
            if ($valid -and $chosen.Count -gt 0) {
                return ($chosen -join ",")
            }
            Write-Warn "Invalid selection '$ans'. Enter build number(s) like 1 or 1,2, or A for all."
        }
    } else {
        Write-Warn "No installed Discord Phoenix builds were found on this PC yet."
        Write-Host "    [1] Discord Stable Phoenix" -ForegroundColor Cyan
        Write-Host "    [2] Discord Canary Phoenix" -ForegroundColor Cyan
        Write-Host "    [3] Discord PTB Phoenix" -ForegroundColor Cyan
        Write-Host "    [4] Discord Phoenix Legacy Beta" -ForegroundColor Cyan
        Write-Host "    [A] All Discord Phoenix builds" -ForegroundColor Yellow
        Write-Host ""
        $fallbackIds = @("stable", "canary", "ptb", "beta")
        $defaultLabel = if ($existingChannels) { "keep '$existingChannels'" } else { "1 = Stable" }
        while ($true) {
            $ans = (Read-Host "  Choose build(s) to target (e.g. 1, 1,2, or A for all) [Enter = $defaultLabel]").Trim()
            if ($ans -eq "") {
                if ($existingChannels) { return $existingChannels }
                return "stable"
            }
            if ($ans -match "^[Aa](ll)?$") {
                return "all"
            }
            $chosen = New-Object System.Collections.Generic.List[string]
            $valid  = $true
            foreach ($tok in ($ans -split "[,;\s]+")) {
                if (-not $tok) { continue }
                $idx = 0
                if ([int]::TryParse($tok, [ref]$idx) -and $idx -ge 1 -and $idx -le 4) {
                    $id = $fallbackIds[$idx - 1]
                    if (-not $chosen.Contains($id)) { $chosen.Add($id) }
                } else {
                    $mapped = Normalize-ChannelsCsv $tok
                    if ($mapped -eq "all") { return "all" }
                    elseif ($mapped) {
                        foreach ($m in ($mapped -split ",")) {
                            if (-not $chosen.Contains($m)) { $chosen.Add($m) }
                        }
                    } else {
                        $valid = $false
                        break
                    }
                }
            }
            if ($valid -and $chosen.Count -gt 0) {
                return ($chosen -join ",")
            }
            Write-Warn "Invalid selection '$ans'. Enter 1-4 (comma-separated) or A for all."
        }
    }
}

function Copy-BinarySafely([string]$src, [string]$dst) {
    try {
        Copy-Item -Path $src -Destination $dst -Force -ErrorAction Stop
        return "copied"
    } catch {
        if (Test-Path $dst) {
            try {
                $stamp = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
                $old   = "$dst.old.$stamp"
                Move-Item -Path $dst -Destination $old -Force -ErrorAction Stop
                Copy-Item -Path $src -Destination $dst -Force -ErrorAction Stop
                return "rotated"
            } catch {
                throw
            }
        }
        throw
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

    $savedCh = Get-SavedChannels $InstallDir
    $watcher = Get-Process -Name "phoenix-stereo" -ErrorAction SilentlyContinue
    $builds  = @(Find-InstalledPhoenixBuilds)

    Write-Host "  Install folder : $InstallDir"
    Write-Host ("  Installed      : " + $(if ($installed) { "YES" } else { "NO" })) -ForegroundColor $(if ($installed) { "Green" } else { "Yellow" })
    Write-Host ("  Target builds  : " + $(if ($savedCh) { $savedCh } else { "(default: all)" })) -ForegroundColor Cyan
    Write-Host ("  Auto-start     : " + $(if ($regVal) { "ENABLED ($regVal)" } else { "DISABLED" })) -ForegroundColor $(if ($regVal) { "Green" } else { "Yellow" })
    Write-Host ("  Watcher active : " + $(if ($watcher) { "RUNNING (PID $(($watcher.Id) -join ', '))" } else { "NOT RUNNING" })) -ForegroundColor $(if ($watcher) { "Green" } else { "Yellow" })
    Write-Host ""
    Write-Host "  Detected Discord Phoenix builds:" -ForegroundColor White
    if ($builds.Count -eq 0) {
        Write-Host "    (none detected)" -ForegroundColor DarkGray
    } else {
        foreach ($b in $builds) {
            $targeted = Test-ChannelTargeted $savedCh $b.Id
            $state = if ($targeted) { "TARGETED" } else { "IGNORED" }
            if ($b.Running) { $state += " · RUNNING PID $($b.Pids -join ',')" }
            $color = if ($targeted) { "Cyan" } else { "DarkGray" }
            Write-Host ("    - {0,-28} ({1}) [{2}]" -f $b.Label, $b.Version, $state) -ForegroundColor $color
        }
    }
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

# 0. Scan Discord Phoenix builds & choose target(s)
$detectedBuilds   = @(Find-InstalledPhoenixBuilds)
$existingChannels = Get-SavedChannels $InstallDir
$selectedChannels = Select-TargetChannels -builds $detectedBuilds -cliChannels $Channels -existingChannels $existingChannels
Write-Ok "Selected target build(s): $selectedChannels"
Write-Host ""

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
$rotated = $false
try {
    $r1 = Copy-BinarySafely -src $bins.Exe -dst $destExe
    $r2 = Copy-BinarySafely -src $bins.Dll -dst $destDll
    if ($r1 -eq "rotated" -or $r2 -eq "rotated") { $rotated = $true }
    $copied = $true
} catch {
    $phoenixProcs = @(Get-PhoenixProcesses)
    if ($phoenixProcs.Count -gt 0) {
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
if ($rotated) {
    Write-Warn "Previous DLL was loaded in a running Discord Phoenix process — updated cleanly via rename; restart that Discord client to load the new DLL."
}

# Persist chosen channels next to phoenix-stereo.exe
Set-Content -Path (Join-Path $InstallDir $ChannelsFile) -Value $selectedChannels -Encoding ASCII
Write-Ok "Saved target build selection ($selectedChannels) to $ChannelsFile"

foreach ($helper in @("update.ps1", "update.bat", "install.ps1", "install.bat")) {
    $srcHelper = Join-Path $ScriptDir $helper
    if (Test-Path $srcHelper) {
        $destHelper = Join-Path $InstallDir $helper
        if ($srcHelper -ne $destHelper) {
            Copy-Item -Path $srcHelper -Destination $destHelper -Force -ErrorAction SilentlyContinue
        }
    }
}

# 4. Register silent auto-start with Windows
$watchArgList = @("--channels", $selectedChannels)
$watchArgStr  = "--channels $selectedChannels"
if (-not $NoAutoStart) {
    Set-ItemProperty -Path $RunRegPath -Name $RunValueName -Value "`"$destExe`" $watchArgStr"
    Write-Ok "Registered silent auto-start (HKCU\...\Run\$RunValueName -> $watchArgStr)."
} else {
    Write-Step "Skipped auto-start registration (-NoAutoStart)."
}

# 5. Start silent background watcher immediately (no console window)
Start-Process -FilePath $destExe -ArgumentList $watchArgList -WorkingDirectory $InstallDir
Start-Sleep -Milliseconds 400
Write-Ok "Started background watcher silently (targets: $selectedChannels)."

Write-Host ""
Write-Host "  Ready!" -ForegroundColor Green
Write-Host "  - Phoenix Stereo now starts automatically with Windows and attaches to: $selectedChannels" -ForegroundColor Gray
Write-Host "  - Re-run .\install.bat or .\update.bat anytime to change targeted Discord builds." -ForegroundColor Gray
Write-Host "  - Look for the Tokyo Night pill at the bottom-left of Discord Phoenix." -ForegroundColor Gray
Write-Host "  - Press Alt+Shift+S anytime to hide/show the overlay." -ForegroundColor Gray
Write-Host "  - Rejoin your voice channel once if you were already in a call." -ForegroundColor Gray
Write-Host ""

if (-not $NoPause) { pause }
