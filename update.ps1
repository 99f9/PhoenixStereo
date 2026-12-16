<#
.SYNOPSIS
    Updates Discord Phoenix Stereo Enabler directly from GitHub Releases (https://github.com/99f9/PhoenixStereo).

.DESCRIPTION
    Checks https://github.com/99f9/PhoenixStereo for the latest release, lets you keep or change
    which installed Discord Phoenix build(s) are targeted (Stable, Canary, PTB, Legacy Beta, or All),
    downloads the Windows x64 release archive, replaces phoenix-stereo.exe and phoenix_stereo_hook.dll
    in %LocalAppData%\PhoenixStereo while preserving your saved phoenix_stereo.ini settings, and
    restarts the silent background watcher.

.EXAMPLE
    .\update.ps1
    Checks GitHub, prompts to keep or change targeted Discord Phoenix builds, and updates if newer.

.EXAMPLE
    .\update.ps1 -CheckOnly
    Only checks for a newer version without modifying anything.

.EXAMPLE
    .\update.ps1 -Channels stable,canary -Force
    Forces a re-download and sets target builds to Stable + Canary non-interactively.

.EXAMPLE
    .\update.ps1 -KeepTargets
    Updates without prompting to change the currently saved target build(s).

.EXAMPLE
    .\update.ps1 -Tag v1.4.2
    Updates directly to a specific GitHub release tag.
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$CheckOnly,
    [switch]$RestartDiscord,
    [switch]$KeepTargets,
    [switch]$NoPause,
    [string]$Channels = "",
    [string]$Tag = "",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "PhoenixStereo")
)

$ErrorActionPreference = "Stop"

# Ensure TLS 1.2 works on Windows PowerShell 5.1
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

$RepoOwner    = "99f9"
$RepoName     = "PhoenixStereo"
$ApiBase      = "https://api.github.com/repos/$RepoOwner/$RepoName/releases"
$RunRegPath   = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$RunValueName = "DiscordPhoenixStereo"
$ExeName      = "phoenix-stereo.exe"
$DllName      = "phoenix_stereo_hook.dll"
$ChannelsFile = "phoenix_stereo_channels.txt"
$ScriptDir    = Split-Path -Parent $MyInvocation.MyCommand.Path

function Write-Banner {
    Write-Host ""
    Write-Host "  ==========================================================" -ForegroundColor Cyan
    Write-Host "   Discord Phoenix Stereo Enabler  |  Updater" -ForegroundColor White
    Write-Host "   Source: https://github.com/$RepoOwner/$RepoName" -ForegroundColor DarkGray
    Write-Host "   Credits: 99f9 (https://github.com/99f9)" -ForegroundColor Magenta
    Write-Host "  ==========================================================" -ForegroundColor Cyan
    Write-Host ""
}

function Write-Step([string]$msg) { Write-Host "  [*] $msg" -ForegroundColor Cyan }
function Write-Ok([string]$msg)   { Write-Host "  [+] $msg" -ForegroundColor Green }
function Write-Warn([string]$msg) { Write-Host "  [!] $msg" -ForegroundColor Yellow }
function Write-Err([string]$msg)  { Write-Host "  [x] $msg" -ForegroundColor Red }

function Parse-SemVer([string]$raw) {
    if (-not $raw) { return $null }
    $clean = $raw.Trim().TrimStart("v", "V")
    $core = ($clean -split "[-+]")[0]
    $parts = $core -split "\."
    if ($parts.Count -lt 1) { return $null }
    try {
        $maj = [int]$parts[0]
        $min = if ($parts.Count -ge 2) { [int]$parts[1] } else { 0 }
        $pat = if ($parts.Count -ge 3) { [int]$parts[2] } else { 0 }
        return New-Object System.Version($maj, $min, $pat)
    } catch {
        return $null
    }
}

function Get-InstalledVersion([string]$dir) {
    $exe = Join-Path $dir $ExeName
    if (Test-Path $exe) {
        try {
            $firstLine = (& $exe --version 2>$null | Select-Object -First 1) -as [string]
            if (-not $firstLine) {
                $firstLine = (& $exe --help 2>$null | Select-Object -First 1) -as [string]
            }
            if ($firstLine -and $firstLine -match "v(\d+\.\d+(?:\.\d+)?)") {
                return "v$($Matches[1])"
            }
        } catch { }
    }
    $verFile = Join-Path $dir "version.txt"
    if (Test-Path $verFile) {
        $v = (Get-Content -Path $verFile -Raw -ErrorAction SilentlyContinue).Trim()
        if ($v) { return $v }
    }
    return $null
}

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

function Select-TargetChannels([object[]]$builds, [string]$cliChannels, [string]$existingChannels, [bool]$keepExisting) {
    if ($cliChannels) {
        $norm = Normalize-ChannelsCsv $cliChannels
        if (-not $norm) {
            Write-Err "Invalid -Channels value '$cliChannels'. Use: stable, canary, ptb, beta, comma-separated list, or all."
            exit 1
        }
        Write-Ok "Target build(s) from -Channels: $norm"
        return $norm
    }
    if ($keepExisting -and $existingChannels) {
        return $existingChannels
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

function Update-AutoStartTarget([string]$destExe, [string]$channelsCsv) {
    try {
        if (Get-ItemProperty -Path $RunRegPath -Name $RunValueName -ErrorAction SilentlyContinue) {
            Set-ItemProperty -Path $RunRegPath -Name $RunValueName -Value "`"$destExe`" --channels $channelsCsv"
            Write-Ok "Updated Windows auto-start target (--channels $channelsCsv)."
        }
    } catch { }
}

function Stop-Watcher {
    $procs = Get-Process -Name "phoenix-stereo" -ErrorAction SilentlyContinue
    if ($procs) {
        Write-Step "Stopping running phoenix-stereo background watcher..."
        $procs | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 350
    }
}

Write-Banner

$installedExe = Join-Path $InstallDir $ExeName
if (-not (Test-Path $installedExe)) {
    Write-Warn "Phoenix Stereo does not appear to be installed in $InstallDir yet."
    Write-Step "Proceeding will install the release into $InstallDir (run install.ps1 to also register Windows auto-start)."
}

$currentTag = Get-InstalledVersion $InstallDir
if ($currentTag) {
    Write-Host "  Installed version : $currentTag" -ForegroundColor Gray
} else {
    Write-Host "  Installed version : (not installed / unknown)" -ForegroundColor DarkGray
}

$existingChannels = Get-SavedChannels $InstallDir
Write-Host ("  Target builds     : " + $(if ($existingChannels) { $existingChannels } else { "(not configured yet)" })) -ForegroundColor Gray
Write-Host ""

# 1. Query GitHub Releases API
$endpoint = if ($Tag) { "$ApiBase/tags/$Tag" } else { "$ApiBase/latest" }
Write-Step "Checking GitHub Releases ($endpoint)..."

$headers = @{
    "User-Agent"           = "PhoenixStereo-Updater"
    "Accept"               = "application/vnd.github+json"
    "X-GitHub-Api-Version" = "2022-11-28"
}

try {
    $release = Invoke-RestMethod -Uri $endpoint -Headers $headers -TimeoutSec 15
} catch {
    Write-Err "Failed to fetch release info from GitHub: $($_.Exception.Message)"
    exit 1
}

$latestTag = [string]$release.tag_name
if (-not $latestTag) {
    Write-Err "GitHub returned a release without a tag_name."
    exit 1
}

Write-Host "  Latest release    : $latestTag" -ForegroundColor Cyan
if ($release.html_url) {
    Write-Host "  Release page      : $($release.html_url)" -ForegroundColor DarkGray
}
Write-Host ""

# 2. Compare versions
$curVer = Parse-SemVer $currentTag
$latVer = Parse-SemVer $latestTag
$isNewer = $true
if ($curVer -and $latVer) {
    $isNewer = ($latVer -gt $curVer)
}

if ($CheckOnly) {
    if ($isNewer) {
        Write-Warn "Update available: $currentTag -> $latestTag"
        Write-Step "Run .\update.ps1 to download and install it."
    } else {
        Write-Ok "Already up to date ($currentTag)."
    }
    Write-Host ""
    exit 0
}

# Prompt/resolve target builds (allows changing targets even when binaries are already up to date)
$detectedBuilds   = @(Find-InstalledPhoenixBuilds)
$selectedChannels = Select-TargetChannels -builds $detectedBuilds -cliChannels $Channels -existingChannels $existingChannels -keepExisting $KeepTargets.IsPresent
$targetsChanged   = ($selectedChannels -ne $existingChannels)

if (-not $isNewer -and -not $Force -and -not $Tag) {
    Write-Ok "Already up to date ($currentTag)."
    if ($targetsChanged -and (Test-Path $installedExe)) {
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        Set-Content -Path (Join-Path $InstallDir $ChannelsFile) -Value $selectedChannels -Encoding ASCII
        Update-AutoStartTarget -destExe $installedExe -channelsCsv $selectedChannels
        Stop-Watcher
        Start-Process -FilePath $installedExe -ArgumentList @("--channels", $selectedChannels) -WorkingDirectory $InstallDir
        Start-Sleep -Milliseconds 350
        Write-Ok "Updated target build(s) to: $selectedChannels (watcher restarted)."
    }
    Write-Host ""
    if (-not $NoPause) { pause }
    exit 0
}

# 3. Pick release zip asset (or direct exe/dll assets)
$assets = @($release.assets)
$zipAsset = $assets | Where-Object { $_.name -match "\.zip$" } | Sort-Object {
    if ($_.name -match "win64|x64|windows") { 0 } else { 1 }
} | Select-Object -First 1

$exeAsset = $assets | Where-Object { $_.name -ieq $ExeName } | Select-Object -First 1
$dllAsset = $assets | Where-Object { $_.name -ieq $DllName } | Select-Object -First 1

if (-not $zipAsset -and (-not ($exeAsset -and $dllAsset))) {
    Write-Err "Release $latestTag does not contain a .zip archive or ($ExeName + $DllName) assets."
    if ($release.html_url) {
        Write-Step "Check manually: $($release.html_url)"
    }
    exit 1
}

# 4. Download & stage into temp directory
$tempRoot = Join-Path $env:TEMP ("phoenix-stereo-update-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
$stageDir = Join-Path $tempRoot "stage"
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

try {
    if ($zipAsset) {
        $zipPath = Join-Path $tempRoot $zipAsset.name
        Write-Step "Downloading $($zipAsset.name)..."
        Invoke-WebRequest -Uri $zipAsset.browser_download_url -Headers @{ "User-Agent" = "PhoenixStereo-Updater" } -OutFile $zipPath -UseBasicParsing
        Write-Step "Extracting archive..."
        Expand-Archive -Path $zipPath -DestinationPath $stageDir -Force
    } else {
        Write-Step "Downloading $ExeName and $DllName..."
        Invoke-WebRequest -Uri $exeAsset.browser_download_url -Headers @{ "User-Agent" = "PhoenixStereo-Updater" } -OutFile (Join-Path $stageDir $ExeName) -UseBasicParsing
        Invoke-WebRequest -Uri $dllAsset.browser_download_url -Headers @{ "User-Agent" = "PhoenixStereo-Updater" } -OutFile (Join-Path $stageDir $DllName) -UseBasicParsing
    }

    $newExe    = Get-ChildItem -Path $stageDir -Filter $ExeName -Recurse -File | Select-Object -First 1
    $newDll    = Get-ChildItem -Path $stageDir -Filter $DllName -Recurse -File | Select-Object -First 1
    $newUpd    = Get-ChildItem -Path $stageDir -Filter "update.ps1" -Recurse -File | Select-Object -First 1
    $newUpdBat = Get-ChildItem -Path $stageDir -Filter "update.bat" -Recurse -File | Select-Object -First 1

    if (-not $newExe -or -not $newDll) {
        Write-Err "Downloaded release archive is missing $ExeName or $DllName."
        exit 1
    }

    # 5. Stop watcher & replace binaries (preserving phoenix_stereo.ini)
    Stop-Watcher
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    $destExe = Join-Path $InstallDir $ExeName
    $destDll = Join-Path $InstallDir $DllName
    $copied  = $false
    $rotated = $false

    try {
        $r1 = Copy-BinarySafely -src $newExe.FullName -dst $destExe
        $r2 = Copy-BinarySafely -src $newDll.FullName -dst $destDll
        if ($r1 -eq "rotated" -or $r2 -eq "rotated") { $rotated = $true }
        $copied = $true
    } catch {
        $phoenixProcs = @(Get-PhoenixProcesses)
        if ($phoenixProcs.Count -gt 0) {
            Write-Warn "Discord Phoenix currently has the previous $DllName loaded."
            $shouldRestart = $RestartDiscord.IsPresent
            if (-not $shouldRestart) {
                $ans = Read-Host "  Close & restart Discord Phoenix now to apply the update? [Y/n]"
                $shouldRestart = ($ans -eq "" -or $ans -match "^[Yy]")
            }
            if ($shouldRestart) {
                $phoenixExePath = ($phoenixProcs | Select-Object -First 1).Path
                Write-Step "Restarting Discord Phoenix..."
                $phoenixProcs | Stop-Process -Force -ErrorAction SilentlyContinue
                Get-Process -Name "discord_media" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
                Start-Sleep -Milliseconds 900
                Copy-Item -Path $newExe.FullName -Destination $destExe -Force -ErrorAction Stop
                Copy-Item -Path $newDll.FullName -Destination $destDll -Force -ErrorAction Stop
                $copied = $true
                if ($phoenixExePath -and (Test-Path $phoenixExePath)) {
                    Start-Process -FilePath $phoenixExePath
                    Write-Ok "Relaunched Discord Phoenix."
                }
            }
        }
        if (-not $copied) {
            Write-Err "Failed to replace binaries in ${InstallDir}: $($_.Exception.Message)"
            Write-Warn "Close Discord Phoenix and re-run .\update.ps1"
            exit 1
        }
    }

    if ($newUpd) {
        $destUpd = Join-Path $InstallDir "update.ps1"
        if ($MyInvocation.MyCommand.Path -ne $destUpd) {
            Copy-Item -Path $newUpd.FullName -Destination $destUpd -Force -ErrorAction SilentlyContinue
        }
    }
    if ($newUpdBat) {
        $destUpdBat = Join-Path $InstallDir "update.bat"
        Copy-Item -Path $newUpdBat.FullName -Destination $destUpdBat -Force -ErrorAction SilentlyContinue
    }
    Set-Content -Path (Join-Path $InstallDir "version.txt") -Value $latestTag -Encoding ASCII
    Set-Content -Path (Join-Path $InstallDir $ChannelsFile) -Value $selectedChannels -Encoding ASCII
    Update-AutoStartTarget -destExe $destExe -channelsCsv $selectedChannels

    Write-Ok "Updated Phoenix Stereo to $latestTag in $InstallDir (settings preserved; targets: $selectedChannels)."
    if ($rotated) {
        Write-Warn "Previous DLL was loaded in a running Discord Phoenix process — updated cleanly via rename; restart that Discord client to load the new DLL."
    }

    # 6. Relaunch silent background watcher
    Start-Process -FilePath $destExe -ArgumentList @("--channels", $selectedChannels) -WorkingDirectory $InstallDir
    Start-Sleep -Milliseconds 400
    Write-Ok "Started updated background watcher silently (targets: $selectedChannels)."
    Write-Host ""
} finally {
    if (Test-Path $tempRoot) {
        Remove-Item -Path $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if (-not $NoPause) { pause }
