<#
.SYNOPSIS
    Updates Discord Phoenix Stereo Enabler directly from GitHub Releases (https://github.com/99f9/PhoenixStereo).

.DESCRIPTION
    Checks https://github.com/99f9/PhoenixStereo for the latest release, downloads the Windows x64
    release archive, replaces phoenix-stereo.exe and phoenix_stereo_hook.dll in %LocalAppData%\PhoenixStereo
    while preserving your saved phoenix_stereo.ini settings, and restarts the silent background watcher.

.EXAMPLE
    .\update.ps1
    Checks GitHub and updates to the latest release if a newer version is available.

.EXAMPLE
    .\update.ps1 -CheckOnly
    Only checks for a newer version without modifying anything.

.EXAMPLE
    .\update.ps1 -Force -RestartDiscord
    Re-downloads the latest release and automatically restarts Discord Phoenix if the old DLL is loaded.

.EXAMPLE
    .\update.ps1 -Tag v1.1.0
    Updates directly to a specific GitHub release tag.
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$CheckOnly,
    [switch]$RestartDiscord,
    [switch]$NoPause,
    [string]$Tag = "",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "PhoenixStereo")
)

$ErrorActionPreference = "Stop"

# Ensure TLS 1.2 works on Windows PowerShell 5.1
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

$RepoOwner = "99f9"
$RepoName  = "PhoenixStereo"
$ApiBase   = "https://api.github.com/repos/$RepoOwner/$RepoName/releases"
$ExeName   = "phoenix-stereo.exe"
$DllName   = "phoenix_stereo_hook.dll"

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

if (-not $isNewer -and -not $Force -and -not $Tag) {
    Write-Ok "Already up to date ($currentTag)."
    Write-Host ""
    exit 0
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

    $newExe = Get-ChildItem -Path $stageDir -Filter $ExeName -Recurse -File | Select-Object -First 1
    $newDll = Get-ChildItem -Path $stageDir -Filter $DllName -Recurse -File | Select-Object -First 1
    $newUpd = Get-ChildItem -Path $stageDir -Filter "update.ps1" -Recurse -File | Select-Object -First 1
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

    try {
        Copy-Item -Path $newExe.FullName -Destination $destExe -Force -ErrorAction Stop
        Copy-Item -Path $newDll.FullName -Destination $destDll -Force -ErrorAction Stop
        $copied = $true
    } catch {
        $phoenixProcs = Get-PhoenixProcesses
        if ($phoenixProcs) {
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

    Write-Ok "Updated Phoenix Stereo to $latestTag in $InstallDir (settings preserved)."

    # 6. Relaunch silent background watcher
    Start-Process -FilePath $destExe -WorkingDirectory $InstallDir
    Start-Sleep -Milliseconds 400
    Write-Ok "Started updated background watcher silently."
    Write-Host ""
} finally {
    if (Test-Path $tempRoot) {
        Remove-Item -Path $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if (-not $NoPause) { pause }