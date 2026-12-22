<div align="center">

# Phoenix Stereo

### True Stereo Audio & Native DSP Overlay for Discord Project Phoenix

[![Latest Release](https://img.shields.io/github/v/release/99f9/PhoenixStereo?style=flat-square&color=5865F2&label=Release)](https://github.com/99f9/PhoenixStereo/releases/latest)
[![Windows x64](https://img.shields.io/badge/OS-Windows%20x64-1e1f22?style=flat-square)](#install)
[![Opus Stereo](https://img.shields.io/badge/Opus-48kHz%20Stereo%20510k-9b59b6?style=flat-square)](#stock-vs-phoenix-stereo)
[![Zero Patch](https://img.shields.io/badge/Discord%20Patching-None-23a559?style=flat-square)](#faq)

**[Install](#install)** · **[Stereo Setup](#stereo-setup)** · **[Controls](#controls)** · **[FAQ](#faq)** · **[Known Issues](#known-issues)** · **[CLI & Build](#cli--build)**

</div>

---

## Stock vs Phoenix Stereo

| Feature | Stock Discord Phoenix | With Phoenix Stereo |
|---|---|---|
| **Mic Capture & Voice Call** | Forced 1ch Mono | **True 2ch Stereo** (`Auto` or `64–510 kbps`, default `320 kbps`) |
| **Self-Mic Test & Voice Messages** | 1ch Mono | **True 48 kHz 2ch Stereo** (`64–510 kbps`) |
| **Live DSP (Gain / EQ / Gate / Comp)** | None | **Real-time lock-free DSP** (`-12` to `+30 dB`, Soft Lim / Hard Clip) |
| **Overlay & Metering** | None | **5 selectable themes**, live L/R VU meters & phase correlation |
| **Discord Files Modified** | — | **0 files** (pure runtime hooks) |

---

## Install

1. Download **[`PhoenixStereoSetup.exe`](https://github.com/99f9/PhoenixStereo/releases/latest)** and launch it.
2. Pick your Discord Phoenix build(s) (**Stable, Canary, PTB, Legacy Beta**) and default bitrate.
3. Click **Install**. Updates and clean uninstalls are handled from the same installer (or via 1-click update inside the overlay).

> [!IMPORTANT]
> If Discord was already connected to a voice channel when you installed, fully close and restart Discord once.

---

## Stereo Setup

Phoenix Stereo fixes Discord automatically, but Windows and Discord's filters must not collapse your mic to mono:

1. **Windows (`mmsys.cpl`)** → **Recording** → your mic → **Properties**:
   - **Advanced**: select **`2 channel, 24 bit, 48000 Hz`** (or 16-bit 48000 Hz)
   - Disable **Audio Enhancements**
2. **Discord (`Settings → Voice & Video`)**:
   - **Input Profile**: `Custom`
   - **Noise Suppression**: `None` · **Echo Cancellation**: `Off` · **AGC**: `Off`
   - **Bypass System Audio Input Processing**: `On`

> [!TIP]
> The overlay's **Win Mic** bar checks your Windows capture format via WASAPI automatically and lets you open `mmsys.cpl` in one click.

---

## Controls

- **`Alt + Shift + S`** — show / hide the overlay anytime
- **4 Tabs** — `Main` (master toggle, gain/rotary, profiles, bitrate) · `DSP` (EQ, HPF, gate, width, Haas) · `Codec` (Opus flags, Voice Msg bitrate) · `Theme` (5 themes)
- **`◐` header button** — cycle themes (`Discord Mana`, `Field OLED`, `Analog VU Rack`, `DAC OLED`, `VU Rack Rotary`)
- **Double-click** any slider or rotary dial to reset · **`Shift + wheel`** for ±3 dB steps

---

## Known Issues

> [!WARNING]
> **510 kbps lag / packet loss**: Using `510 kbps` for long periods with loud audio can cause lag or packet loss on Discord's voice transport. Switch to **`320 kbps`** (default) to avoid this.

> [!CAUTION]
> **Account logout / email re-verification**: Some users have reported being logged out of Discord and prompted to re-verify their email address. We do not know yet whether this is caused by Phoenix Stereo, but we are actively investigating it.

---

## FAQ

<details>
<summary><strong>Why does the overlay say <code>DUAL-MONO</code>?</strong></summary>

Your Windows recording device is still configured as 1-channel mono. Switch it to `2 channel, 48000 Hz` in `mmsys.cpl` (or use a stereo interface / VoiceMeeter / GoXLR) and rejoin voice.
</details>

<details>
<summary><strong>Does this patch or modify Discord files?</strong></summary>

No. It runs as a lightweight background watcher that loads `phoenix_stereo_hook.dll` in memory and resolves all 17 hooks structurally at runtime. Closing Discord leaves it 100% stock.
</details>

<details>
<summary><strong>Where are logs and config stored?</strong></summary>

`%LocalAppData%\PhoenixStereo\phoenix_stereo.log` and `%LocalAppData%\PhoenixStereo\phoenix_stereo.ini`.
</details>

---

## CLI & Build

<details>
<summary><strong>CLI usage & flags</strong></summary>

```powershell
& "$env:LOCALAPPDATA\PhoenixStereo\phoenix-stereo.exe" --console
& "$env:LOCALAPPDATA\PhoenixStereo\phoenix-stereo.exe" --verify "$env:LOCALAPPDATA\Discord\phoenix-2.0.101989\Discord.exe"
```

Common flags: `--channels <stable|canary|ptb|beta|all>`, `--console`, `--once`, `--verify <path>`, `--bitrate <auto|64-510>`, `--gain <-12..+30>`, `--theme <mana|field|rack|dac|rack_rotary>`, `--vbr`, `--cbr`, `--no-celt`, `--no-ui`, `--expanded`, `--verbose`, `--reset-config`.
</details>

<details>
<summary><strong>Building from source</strong> (Windows x64 · Rust · zero external crates)</summary>

```powershell
cargo test --workspace
cargo build --release --workspace
```
</details>

---

<div align="center">
Made by <a href="https://github.com/99f9"><strong>99f9</strong></a> · <sub>Vibe coded: yes</sub>
</div>
