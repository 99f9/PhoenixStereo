<div align="center">

# Phoenix Stereo

**True 510 kbps stereo mic audio, a dB volume booster, and a Tokyo Night overlay for Discord Project Phoenix.**

[![Platform](https://img.shields.io/badge/Windows-x64-1f2233?style=flat-square&logo=windows&logoColor=7aa2f7)](#)
[![Discord Phoenix](https://img.shields.io/badge/Discord%20Phoenix-2.0%20%2B%20Beta-1f2233?style=flat-square&colorA=1f2233&colorB=7aa2f7)](#)
[![Codec](https://img.shields.io/badge/Opus-510%20kbps%20Stereo-1f2233?style=flat-square&colorA=1f2233&colorB=bb9af7)](#)
[![Zero Patch](https://img.shields.io/badge/Disk%20Patching-None-1f2233?style=flat-square&colorA=1f2233&colorB=9ece6a)](#)
[![Author](https://img.shields.io/badge/by-99f9-1f2233?style=flat-square&logo=github&logoColor=f7768e)](https://github.com/99f9)

</div>

---

Discord Project Phoenix (and Discord Electron) downmixes microphone capture to mono even when you use a stereo interface. **Phoenix Stereo** fixes this at runtime without touching any Discord files - attaches automatically.

### What it does
- **True 2-channel stereo up to 510 kbps (live bitrate)** — configurable mid-call (`Auto` follows Discord's channel slider, or `64–510 kbps`, default `320 kbps` to avoid 510k MTU/jitter cutouts) with CBR / Constrained VBR, CELT-only, 20 kHz fullband, music signal, complexity 8 (toggleable to 10), 24-bit input, and DTX off.
- **True Stereo Self-Mic Test & Voice Messages** — upgrades Settings -> Mic Test loopback and Voice Message Ogg/Opus recordings (`64–510 kbps`, right-click in Codec tab) to true 48 kHz 2-channel stereo with isolated DSP.
- **Real-time DSP suite** — built-in dB booster (`-12` to `+30 dB`), Soft Limiter / Hard Clip overdrive, Stereo Width (`0–200%`), Balance, Swap L/R, Haas mono-to-stereo widener, 3-Band EQ, 80 Hz HPF, Noise Gate, and 3:1 Voice Compressor.
- **Tokyo Night 3-tab overlay** — `Main` / `DSP` / `Codec` tabs, 4 named profiles (`Clean`, `Vocal`, `Music`, `Boost`), live L/R peak meters, live bitrate & L/R phase correlation meter, and automatic Windows WASAPI mono/44.1 kHz warning (1-click opens `mmsys.cpl`).
- **Global hotkeys & 1-click auto-update** — works in-game (`Alt+Shift+S/T/B/P`), auto-starts silently with Windows, and downloads/installs [GitHub releases](https://github.com/99f9/PhoenixStereo/releases) directly from the overlay.

> **Tested on:** **Official Discord Phoenix 2.0** (`2.0.35785.0` Stable & `2.0.35742.0` Canary, Windows x64 — Stable / PTB / Canary supported) and **Legacy Beta `0.1.0.2208`** (alongside **[sunbird.tools](https://sunbird.tools)**). Hooks resolve structurally in `discord_media_core.dll` (or `Discord.exe` on legacy builds), so newer builds can be checked anytime with `phoenix-stereo.exe --verify`.

---

## Install

Download a release (or clone this repo) and double-click **`install.bat`** *(auto-elevates as Admin and bypasses PowerShell execution policy)*, or run the PowerShell script directly:

```powershell
.\install.ps1
```

> If PowerShell blocks local scripts, run `install.bat` or:
> ```powershell
> powershell -ExecutionPolicy Bypass -File .\install.ps1
> ```

The installer scans your PC for installed Discord Phoenix builds (Stable, Canary, PTB, Legacy Beta), lets you pick which build(s) to target (or **All**), copies the files to `%LocalAppData%\PhoenixStereo`, enables silent startup with Windows, and launches the background watcher right away. If you don't have prebuilt binaries in the folder, it builds them automatically with `cargo`.

To update to the latest GitHub release or change your targeted Discord builds (preserving your settings), double-click **`update.bat`** (also copied into `%LocalAppData%\PhoenixStereo`) or run:

```powershell
# Update from github.com/99f9/PhoenixStereo (or change target builds)
.\update.ps1

.\install.ps1 -Channels stable,canary   # non-interactive build selection (or "all")
.\install.ps1 -Status
.\install.ps1 -Uninstall
```

---

## Getting True Stereo (Required Setup)

Phoenix Stereo handles Discord's side automatically, but Windows and Discord's voice filters still need to pass stereo through:

1. **Windows Sound Settings** (`mmsys.cpl` -> **Recording** -> your mic / virtual mixer -> **Properties**)
   - **Advanced**: pick **2 channel, 24 bit, 48000 Hz** (or 16-bit 48000 Hz)
   - Turn **Audio Enhancements** off
2. **Discord Phoenix** (**Settings -> Voice & Video**)
   - **Input Profile**: `Custom` (or `Studio`)
   - **Noise Suppression**: `None`
   - **Echo Cancellation**: `Off`
   - **Automatic Gain Control**: `Off`
   - **Automatically Adjust Input Sensitivity**: `Off` *(move the slider all the way left for open stereo/music)*
   - **Bypass System Audio Input Processing**: `On`

> If you were already in a voice channel when installing, fully close discord.

---

## Overlay Controls

Once Discord Phoenix is open, a small pill (`STEREO · 510k`) appears near the bottom-left of the window.

| Control | What it does |
|---|---|
| **Tabs (`Main` / `DSP` / `Codec`)** | Switch between Profiles & Boost, Spatial/EQ/Gate DSP, and Opus/Setup tools |
| **Profiles (`Clean` / `Vocal` / `Music` / `Boost`)** | 1-click DSP presets |
| **Sliders (drag / wheel / double-click)** | Adjust Gain, Width, Balance, and 3-Band EQ live; double-click resets |
| **Win Mic status strip** | Warns if Windows mic is Mono or not 48 kHz; click to open Sound Settings |
| **`Alt + Shift + S`** | Show or hide the overlay anytime |
| **`Alt + Shift + T`** | Toggle Stereo ON / OFF |
| **`Alt + Shift + B`** | Toggle Gain Boost (`0 dB` ↔ saved boost) |
| **`Alt + Shift + P`** | Cycle audio profile (`Clean` → `Vocal` → `Music` → `Boost`) |
| **Right-click pill** or **`×`** | Hide the overlay |

---

## Troubleshooting

- **Overlay says `DUAL-MONO`** — your mic or Windows input device is running in 1-channel mono. Switch it to 2-channel 48000 Hz in Windows Sound Settings (or route through VoiceMeeter / GoXLR / a stereo interface) and rejoin the call.
- **Don't see the overlay?** — press `Alt + Shift + S`, or run `.\install.ps1 -Status` to check if the watcher is active.
- **Need logs?** — check `%LocalAppData%\PhoenixStereo\phoenix_stereo.log`, or run with `--console --verbose`.

---

<details>
<summary><strong>CLI usage & flags</strong></summary>

Normally `phoenix-stereo.exe` starts silently with no console window. If you want to watch live logs or pass flags from a terminal:

```powershell
# Stream live status and hook logs in your terminal
& "$env:LOCALAPPDATA\PhoenixStereo\phoenix-stereo.exe" --console

# Start with +6 dB boost and expanded panel
& "$env:LOCALAPPDATA\PhoenixStereo\phoenix-stereo.exe" --gain +6 --expanded --console

# Check that all 9 hooks match your Discord Phoenix installation (automatically checks discord_media_core.dll on 2.0)
& "$env:LOCALAPPDATA\PhoenixStereo\phoenix-stereo.exe" --verify "$env:LOCALAPPDATA\Discord\phoenix-2.0.101321\Discord.exe"
```

| Flag | Description |
|---|---|
| `--channels <list>` | Target specific build(s): `stable`, `canary`, `ptb`, `beta`, comma list, or `all` |
| `--stable-only` / `--all-channels` | Shorthand for `--channels stable` or `--channels all` |
| `--console` | Attach/open a console and stream live logs |
| `--once` | Attach to running Discord Phoenix and exit |
| `--launch <path>` | Launch Discord Phoenix and attach automatically |
| `--verify <path>` | Offline check of all 17 signatures against a Phoenix binary |
| `--check-update` | Check `github.com/99f9/PhoenixStereo` for a newer release |
| `--bitrate <auto\|64-510>` | Voice call Opus bitrate in kbps, or `auto` for Discord slider (default `320`) |
| `--gain <dB>` | Set initial volume boost (`-12` to `+30`, default `0`) |
| `--vbr` / `--cbr` | Toggle Constrained VBR vs Constant Bitrate |
| `--no-celt` | Let Opus choose SILK/Hybrid/CELT automatically |
| `--no-music` | Disable `OPUS_SIGNAL_MUSIC` |
| `--no-fullband` | Disable forced 20 kHz fullband |
| `--allow-dtx` | Allow Opus DTX |
| `--complexity <0-10>` | Opus encoder complexity (default `8`) |
| `--lsb-depth <8-24>` | Input bit-depth hint (default `24`) |
| `--no-apm-guard` | Disable automatic dual-mono recovery |
| `--no-mic-test-stereo` | Disable true 2ch stereo in Settings -> Mic Test |
| `--no-voice-msg-stereo` | Disable true 2ch stereo Ogg/Opus for Voice Messages |
| `--voice-msg-bitrate <64-510>` | Stereo Voice Message bitrate in kbps (default `128`) |
| `--no-ui` / `--expanded` | Disable overlay or start it expanded |
| `--verbose` | Log periodic PCM/Opus stereo stats |
| `--reset-config` | Reset `phoenix_stereo.ini` to defaults |

</details>

<details>
<summary><strong>How it works under the hood</strong></summary>

Discord Project Phoenix uses a native Rust media engine (`libdiscord/media_engine`) linked with `libopus 1.5.2`, packaged inside `discord_media_core.dll` on official Phoenix 2.0 builds (or embedded in `Discord.exe` / `discord_media.exe` on legacy beta builds). Instead of patching binaries on disk, `phoenix_stereo_hook.dll` structurally resolves all 9 entry points in `.text`, auto-extracts version-specific struct offsets (`capture_format`), decodes each x64 prologue boundary dynamically, and installs inline trampoline hooks:

1. `AudioDeviceManager::open_device` & `reopen_device` — switches `capture_format.channels` from `1` to `2` so WASAPI capture stops downmixing stereo devices.
2. `VoiceProcessingStage::configure` — sets `multi_channel_capture = true` so APM doesn't collapse channels to mono.
3. `AudioProcessing::process_capture` — stereo guard that preserves L/R separation if a DSP stage downmixes the frame.
4. `Conn::set_codecs` & `OpusEncoder::new` — enables `stereo_send` and 2-channel `OPUS_APPLICATION_AUDIO`.
5. `opus_encoder_create` & `opus_encoder_ctl` — locks Opus to 510 kbps CBR, CELT-only, Music signal, 20 kHz fullband, complexity 10, 24-bit depth, and DTX off, preventing runtime downgrades.
6. `opus_encode_float` — runs the lock-free dB booster + soft limiter, applies live UI changes mid-call, and feeds the L/R level meters.

</details>

<details>
<summary><strong>Building from source</strong></summary>

Requires Windows x64 and the [Rust toolchain](https://rustup.rs). Zero external crates are used.

```powershell
cargo test --workspace
cargo build --release --workspace
```

Binaries are written to `target/release/`:
- `phoenix-stereo.exe`
- `phoenix_stereo_hook.dll`

</details>

---

<div align="center">
Made by <a href="https://github.com/99f9"><strong>99f9</strong></a><br>
<sub>Vibe coded: yes</sub>
</div>
