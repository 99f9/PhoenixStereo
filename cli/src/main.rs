//! Discord Phoenix Stereo Enabler — Silent Auto-Watcher & CLI (`phoenix-stereo.exe`).
//!
//! Built with the Windows GUI subsystem so auto-starting on boot or double-clicking
//! never flashes a console window. Automatically attaches to the parent terminal when
//! invoked with CLI flags (`--help`, `--verify`, `--console`, `--once`, etc.).

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod win32;

use core::ffi::c_void;
use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use phoenix_stereo_shared::{
    calc_stolen_len, normalize_gate_boost_x, parse_pe64_pdata, parse_pe64_text,
    resolve_stereo_hooks_with_pdata,
    updater::{self, UpdateCheckResult},
    StereoConfig, UiTheme, MAX_GAIN_DB, MIN_GAIN_DB,
};
use win32::*;

const HOOK_DLL_NAME: &str = "phoenix_stereo_hook.dll";
const SINGLE_INSTANCE_MUTEX: &str = "Local\\PhoenixStereoWatcher_99f9";
const CHANNELS_FILE: &str = "phoenix_stereo_channels.txt";

/// Selected Discord Phoenix release channel(s) to target.
/// Classic Electron Discord (`\app-1.0.*\`) is always excluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChannelFilter {
    stable: bool,
    canary: bool,
    ptb: bool,
    beta: bool,
}

impl ChannelFilter {
    const fn all() -> Self {
        Self {
            stable: true,
            canary: true,
            ptb: true,
            beta: true,
        }
    }

    const fn stable_only() -> Self {
        Self {
            stable: true,
            canary: false,
            ptb: false,
            beta: false,
        }
    }

    fn is_all(self) -> bool {
        self.stable && self.canary && self.ptb && self.beta
    }

    fn parse(raw: &str) -> Self {
        let mut f = Self {
            stable: false,
            canary: false,
            ptb: false,
            beta: false,
        };
        let mut any = false;
        for tok in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
            let t = tok.trim().to_ascii_lowercase();
            if t.is_empty() {
                continue;
            }
            match t.as_str() {
                "all" | "*" => return Self::all(),
                "stable" | "discord" => {
                    f.stable = true;
                    any = true;
                }
                "canary" | "discordcanary" => {
                    f.canary = true;
                    any = true;
                }
                "ptb" | "discordptb" => {
                    f.ptb = true;
                    any = true;
                }
                "beta" | "legacy" | "discordphoenix" => {
                    f.beta = true;
                    any = true;
                }
                _ => {}
            }
        }
        if any { f } else { Self::all() }
    }

    fn to_csv(self) -> String {
        if self.is_all() {
            return "all".to_string();
        }
        let mut parts = Vec::new();
        if self.stable {
            parts.push("stable");
        }
        if self.canary {
            parts.push("canary");
        }
        if self.ptb {
            parts.push("ptb");
        }
        if self.beta {
            parts.push("beta");
        }
        if parts.is_empty() {
            "all".to_string()
        } else {
            parts.join(",")
        }
    }

    fn matches_path(self, path: &Path) -> bool {
        let low = path.to_string_lossy().to_ascii_lowercase();
        // Always reject classic Electron Discord (`\Discord*\app-1.0.*`).
        if low.contains("\\discord\\app-")
            || low.contains("\\discordcanary\\app-")
            || low.contains("\\discordptb\\app-")
        {
            return false;
        }
        if low.contains("\\discordcanary\\") || low.ends_with("\\discordcanary.exe") {
            return self.canary;
        }
        if low.contains("\\discordptb\\") || low.ends_with("\\discordptb.exe") {
            return self.ptb;
        }
        if low.contains("\\discordphoenix\\")
            || (!low.contains("\\phoenix-") && low.contains("\\app\\"))
        {
            return self.beta;
        }
        if low.contains("\\discord\\phoenix-") || low.contains("\\discord\\") {
            return self.stable;
        }
        self.stable || self.beta
    }
}

fn load_saved_channel_filter(exe_dir: &Path) -> Option<ChannelFilter> {
    let raw = fs::read_to_string(exe_dir.join(CHANNELS_FILE)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(ChannelFilter::parse(trimmed))
}

/// Explicit CLI overrides so saved in-app UI settings / drag position persist across runs.
#[derive(Default)]
struct ConfigOverrides {
    bitrate_kbps: Option<u16>,
    gain_db: Option<i16>,
    gate_boost_x: Option<u8>,
    cbr: Option<bool>,
    force_celt: Option<bool>,
    music_signal: Option<bool>,
    fullband: Option<bool>,
    disable_dtx: Option<bool>,
    complexity: Option<u8>,
    lsb_depth: Option<u8>,
    apm_stereo_guard: Option<bool>,
    mic_test_stereo: Option<bool>,
    voice_msg_stereo: Option<bool>,
    voice_msg_bitrate_kbps: Option<u16>,
    ui_enabled: Option<bool>,
    ui_minimized: Option<bool>,
    ui_theme: Option<UiTheme>,
    verbose_stats: Option<bool>,
    reset_config: bool,
}

impl ConfigOverrides {
    fn apply(&self, cfg: &mut StereoConfig) {
        if let Some(v) = self.bitrate_kbps {
            cfg.bitrate_kbps = v;
        }
        if let Some(v) = self.gain_db {
            cfg.gain_db = v;
        }
        if let Some(v) = self.gate_boost_x {
            cfg.gate_boost_x = v;
        }
        if let Some(v) = self.cbr {
            cfg.cbr = v;
        }
        if let Some(v) = self.force_celt {
            cfg.force_celt = v;
        }
        if let Some(v) = self.music_signal {
            cfg.music_signal = v;
        }
        if let Some(v) = self.fullband {
            cfg.fullband = v;
        }
        if let Some(v) = self.disable_dtx {
            cfg.disable_dtx = v;
        }
        if let Some(v) = self.complexity {
            cfg.complexity = v;
        }
        if let Some(v) = self.lsb_depth {
            cfg.lsb_depth = v;
        }
        if let Some(v) = self.apm_stereo_guard {
            cfg.apm_stereo_guard = v;
        }
        if let Some(v) = self.mic_test_stereo {
            cfg.mic_test_stereo = v;
        }
        if let Some(v) = self.voice_msg_stereo {
            cfg.voice_msg_stereo = v;
        }
        if let Some(v) = self.voice_msg_bitrate_kbps {
            cfg.voice_msg_bitrate_kbps = v;
        }
        if let Some(v) = self.ui_enabled {
            cfg.ui_enabled = v;
        }
        if let Some(v) = self.ui_minimized {
            cfg.ui_minimized = v;
        }
        if let Some(v) = self.ui_theme {
            cfg.ui_theme = v;
        }
        if let Some(v) = self.verbose_stats {
            cfg.verbose_stats = v;
        }
    }
}

struct Args {
    overrides: ConfigOverrides,
    oop_only: bool,
    in_process_only: bool,
    target_pid: Option<u32>,
    channels: Option<String>,
    stable_only: bool,
    all_channels: bool,
    once: bool,
    console_mode: bool,
    silent_mode: bool,
    launch_path: Option<PathBuf>,
    verify_path: Option<PathBuf>,
    check_update: bool,
    show_version: bool,
    show_help: bool,
}

/// Ensures stdout/stderr are connected to a console when running in CLI mode,
/// while preserving redirected pipes and keeping background/auto-start mode 100% silent.
fn attach_cli_console(alloc_if_missing: bool) -> bool {
    unsafe {
        let h_out = GetStdHandle(STD_OUTPUT_HANDLE);
        if !h_out.is_null() && h_out != INVALID_HANDLE_VALUE && GetFileType(h_out) != FILE_TYPE_UNKNOWN {
            return true;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) != FALSE {
            return true;
        }
        if alloc_if_missing {
            return AllocConsole() != FALSE;
        }
        false
    }
}

fn print_help() {
    println!(
        "Discord Phoenix Stereo Enabler v{} — by 99f9 (https://github.com/99f9/PhoenixStereo)\n\
         True 2-channel stereo microphone (Auto / 64-510 kbps), built-in dB volume booster, and Tokyo-Night\n\
         docked overlay UI for Discord Phoenix (zero disk patching, silent auto-start).\n\n\
         USAGE:\n\
           phoenix-stereo.exe [OPTIONS]\n\n\
         RUN MODES:\n\
           (no flags)          Silent background watcher (no console window, single-instance)\n\
           --console           Attach/open console and stream live hook logs\n\
           --silent            Force silent background mode (no console output)\n\
           --once              Attach to currently running target process(es) and exit\n\
           --launch <PATH>     Launch Discord Phoenix from <PATH> and attach automatically\n\
           --verify <PATH>     Offline dry-run: verify all 17 hooks against Discord.exe / discord_media_core.dll\n\
           --check-update      Check GitHub (99f9/PhoenixStereo) for a newer release\n\n\
         AUDIO OPTIONS:\n\
           --bitrate <auto|64-510> Voice call Opus bitrate in kbps, or 'auto' for Discord slider (default: 320)\n\
           --gain <dB>         Built-in mic volume boost/cut in dB (-12..=+30, default: 0)\n\
           --gate-boost <1|2|5|10|20> Unclamped Opus float gate booster (1x, 2x, 5x, 10x, 20x; default: 1x)\n\
           --vbr               Use Constrained Opus VBR instead of forcing CBR\n\
           --no-celt           Do not force MODE_CELT_ONLY (let Opus pick SILK/Hybrid/CELT)\n\
           --no-music          Do not set OPUS_SIGNAL_MUSIC\n\
           --no-fullband       Do not force 20 kHz fullband bandwidth\n\
           --allow-dtx         Keep Opus DTX enabled (default forces DTX off)\n\
           --complexity <0-10> Opus encoder complexity (default: 8)\n\
           --lsb-depth <8-24>  PCM input precision hint in bits (default: 24)\n\
           --no-apm-guard      Disable automatic stereo recovery if APM/Krisp collapses L/R\n\
           --no-mic-test-stereo  Disable true 2ch stereo in Settings -> Mic Test\n\
           --no-voice-msg-stereo Disable true 2ch stereo Ogg/Opus for Voice Messages\n\
           --voice-msg-bitrate <64-510> Stereo Voice Message Opus bitrate in kbps (default: 128)\n\n\
         UI & TARGETING OPTIONS:\n\
           --channels <LIST>   Target specific build(s): stable, canary, ptb, beta, comma list, or all\n\
           --stable-only       Only target Discord Stable Phoenix\n\
           --all-channels      Target all Discord Phoenix builds (Stable/Canary/PTB/Beta)\n\
           --no-ui             Disable the in-app docked overlay UI\n\
           --expanded          Start the overlay UI expanded instead of minimized pill\n\
           --theme <NAME>      Overlay UI theme: mana (default), field, rack, dac, rack_rotary\n\
           --verbose           Log periodic per-frame PCM/Opus stereo diagnostics\n\
           --reset-config      Reset phoenix_stereo.ini to defaults before applying flags\n\
           --in-process        Only target Phoenix Discord/PTB/Canary (skip `discord_media.exe`)\n\
           --oop               Only target `discord_media.exe` (skip Phoenix main process)\n\
           --pid <PID>         Attach directly to a specific process ID\n\
           -V, --version       Print installed version and exit\n\
           -h, --help          Show this help message\n\n\
         IN-APP UI SHORTCUTS:\n\
           Click pill          Expand / minimize settings panel\n\
           Drag header/pill    Move overlay anywhere inside Discord Phoenix (auto-saved)\n\
           Scroll sliders      Fine-tune Gain / Width / Balance / 3-Band EQ\n\
           Double-click slider Reset slider to default\n\
           Alt+Shift+S         Hide / show overlay\n\
           Right-click pill    Hide overlay completely",
        updater::APP_VERSION
    );
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        overrides: ConfigOverrides::default(),
        oop_only: false,
        in_process_only: false,
        target_pid: None,
        channels: None,
        stable_only: false,
        all_channels: false,
        once: false,
        console_mode: false,
        silent_mode: false,
        launch_path: None,
        verify_path: None,
        check_update: false,
        show_version: false,
        show_help: false,
    };

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => args.show_help = true,
            "-V" | "--version" => args.show_version = true,
            "--check-update" => args.check_update = true,
            "--console" | "--cli" => args.console_mode = true,
            "--silent" | "--background" | "--autostart" => args.silent_mode = true,
            "--bitrate" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--bitrate requires 'auto' or 64..=510 (kbps)".to_string())?;
                if val.eq_ignore_ascii_case("auto") || val == "0" {
                    args.overrides.bitrate_kbps = Some(0);
                } else {
                    let n: u16 = val
                        .parse()
                        .map_err(|_| format!("invalid bitrate '{val}' (expected 'auto' or 64..=510)"))?;
                    if !(64..=510).contains(&n) {
                        return Err(format!("bitrate {n} out of range (64..=510 or 'auto')"));
                    }
                    args.overrides.bitrate_kbps = Some(n);
                }
            }
            "--vbr" => args.overrides.cbr = Some(false),
            "--gate-boost" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--gate-boost requires 1, 2, 5, or 10".to_string())?;
                let clean = val.trim().trim_end_matches(['x', 'X']);
                let n: u8 = clean
                    .parse()
                    .map_err(|_| format!("invalid gate-boost '{val}' (expected 1, 2, 5, or 10)"))?;
                args.overrides.gate_boost_x = Some(normalize_gate_boost_x(n));
            }
            "--cbr" => args.overrides.cbr = Some(true),
            "--no-celt" => args.overrides.force_celt = Some(false),
            "--no-music" => args.overrides.music_signal = Some(false),
            "--no-fullband" => args.overrides.fullband = Some(false),
            "--allow-dtx" => args.overrides.disable_dtx = Some(false),
            "--no-apm-guard" => args.overrides.apm_stereo_guard = Some(false),
            "--no-mic-test-stereo" => args.overrides.mic_test_stereo = Some(false),
            "--no-voice-msg-stereo" => args.overrides.voice_msg_stereo = Some(false),
            "--voice-msg-bitrate" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--voice-msg-bitrate requires 64..=510 (kbps)".to_string())?;
                let n: u16 = val
                    .parse()
                    .map_err(|_| format!("invalid voice-msg-bitrate '{val}'"))?;
                if !(64..=510).contains(&n) {
                    return Err(format!("voice-msg-bitrate {n} out of range (64..=510)"));
                }
                args.overrides.voice_msg_bitrate_kbps = Some(n);
            }
            "--no-ui" => args.overrides.ui_enabled = Some(false),
            "--ui" => args.overrides.ui_enabled = Some(true),
            "--expanded" => args.overrides.ui_minimized = Some(false),
            "--minimized" => args.overrides.ui_minimized = Some(true),
            "--theme" => {
                let val = it.next().ok_or_else(|| {
                    "--theme requires mana, field, rack, dac, or rack_rotary".to_string()
                })?;
                let theme = UiTheme::from_key(&val).ok_or_else(|| {
                    format!("invalid theme '{val}' (expected mana, field, rack, dac, or rack_rotary)")
                })?;
                args.overrides.ui_theme = Some(theme);
            }
            "--verbose" => args.overrides.verbose_stats = Some(true),
            "--reset-config" => args.overrides.reset_config = true,
            "--in-process" => args.in_process_only = true,
            "--oop" => args.oop_only = true,
            "--stable-only" => args.stable_only = true,
            "--all-channels" => args.all_channels = true,
            "--channels" => {
                let val = it.next().ok_or_else(|| {
                    "--channels requires a channel list (stable, canary, ptb, beta, or all)"
                        .to_string()
                })?;
                args.channels = Some(val);
            }
            "--once" => args.once = true,
            "--pid" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--pid requires a numeric process ID".to_string())?;
                let pid: u32 = val.parse().map_err(|_| format!("invalid PID '{val}'"))?;
                args.target_pid = Some(pid);
            }
            "--gain" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--gain requires a value in dB (e.g. 6 or +12)".to_string())?;
                let db: i16 = val
                    .trim_start_matches('+')
                    .parse()
                    .map_err(|_| format!("invalid gain '{val}'"))?;
                if !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&db) {
                    return Err(format!(
                        "gain {db} dB out of range ({MIN_GAIN_DB}..=+{MAX_GAIN_DB})"
                    ));
                }
                args.overrides.gain_db = Some(db);
            }
            "--complexity" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--complexity requires 0..=10".to_string())?;
                let n: u8 = val
                    .parse()
                    .map_err(|_| format!("invalid complexity '{val}'"))?;
                if n > 10 {
                    return Err(format!("complexity {n} out of range (0..=10)"));
                }
                args.overrides.complexity = Some(n);
            }
            "--lsb-depth" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--lsb-depth requires 8..=24".to_string())?;
                let n: u8 = val
                    .parse()
                    .map_err(|_| format!("invalid lsb-depth '{val}'"))?;
                if !(8..=24).contains(&n) {
                    return Err(format!("lsb-depth {n} out of range (8..=24)"));
                }
                args.overrides.lsb_depth = Some(n);
            }
            "--launch" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--launch requires a path to Discord.exe".to_string())?;
                args.launch_path = Some(PathBuf::from(val));
            }
            "--verify" => {
                let val = it
                    .next()
                    .ok_or_else(|| {
                        "--verify requires a path to Discord.exe, discord_media_core.dll, or discord_media.exe".to_string()
                    })?;
                args.verify_path = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown option: {other} (try --help)")),
        }
    }
    Ok(args)
}

fn verify_binary(path: &Path) -> Result<(), String> {
    // On Official Discord Phoenix 2.0, the audio engine moved from Discord.exe into sibling `discord_media_core.dll`.
    let effective_path = if let Some(parent) = path.parent() {
        let is_media_core = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("discord_media_core.dll"))
            .unwrap_or(false);
        let sibling_mc = parent.join("discord_media_core.dll");
        if !is_media_core && sibling_mc.is_file() {
            println!(
                "Detected Discord Phoenix 2.0 layout -> scanning sibling {}",
                sibling_mc.display()
            );
            sibling_mc
        } else {
            path.to_path_buf()
        }
    } else {
        path.to_path_buf()
    };

    println!("Verifying PE binary: {}", effective_path.display());
    let data = fs::read(&effective_path)
        .map_err(|e| format!("failed to read {}: {e}", effective_path.display()))?;
    let header_len = data.len().min(4096);
    let text = parse_pe64_text(&data[..header_len])
        .ok_or_else(|| "not a valid PE32+ (x64) binary with a .text section".to_string())?;

    let end = (text.raw_offset + text.raw_size).min(data.len());
    if text.raw_offset >= end {
        return Err(".text section bounds are invalid".to_string());
    }
    let text_bytes = &data[text.raw_offset..end];
    println!(
        "  PE64 image_base={:#x}, .text rva={:#x}, raw={:#x}, size={:#x} ({:.2} MB)",
        text.image_base,
        text.rva,
        text.raw_offset,
        text_bytes.len(),
        text_bytes.len() as f64 / (1024.0 * 1024.0)
    );

    let is_phoenix_2 = effective_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("discord_media_core.dll"))
        .unwrap_or(false);

    let pdata_slice = parse_pe64_pdata(&data[..header_len]).and_then(|(_, sz, raw_off)| {
        let end = raw_off.checked_add(sz)?;
        data.get(raw_off..end)
    });

    let t0 = Instant::now();
    let resolved = resolve_stereo_hooks_with_pdata(text_bytes, text.rva, pdata_slice);
    let scan_ms = t0.elapsed().as_millis();
    println!(
        "  Scanned in {scan_ms} ms | capture_format=+({:#x}/{:#x}) | tap_ch=+({:#x}/{:#x}) | ogg_ch=+{:#x}",
        resolved.capture_sr_off,
        resolved.capture_ch_off,
        resolved.tap_ch_off,
        resolved.tap_consumer_ch_off,
        resolved.ogg_header_ch_off
    );

    let mut all_ok = true;
    let mut ok_count = 0usize;
    let mut expected_count = 0usize;
    for (name, rva_opt, req_on_beta) in resolved.entries() {
        let required = is_phoenix_2 || req_on_beta;
        if required {
            expected_count += 1;
        }
        if let Some(rva) = rva_opt {
            let off = rva - text.rva;
            let va = text.image_base + rva as u64;
            let slice = &text_bytes[off..(off + 32).min(text_bytes.len())];
            if let Some(stolen_len) = calc_stolen_len(slice) {
                let prologue: Vec<String> = slice[..stolen_len]
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect();
                println!(
                    "  [OK]   {name:32} -> rva={rva:#010x} (va={va:#x}), stolen={stolen_len}B [{}]",
                    prologue.join(" ")
                );
                if required {
                    ok_count += 1;
                }
            } else {
                all_ok = false;
                println!("  [FAIL] {name:32} -> rva={rva:#010x} has unsupported prologue");
            }
        } else if required {
            all_ok = false;
            println!("  [FAIL] {name:32} -> not uniquely resolved");
        } else {
            println!("  [SKIP] {name:32} -> Phoenix 2.0 only (not present in Legacy Beta)");
        }
    }

    if all_ok {
        println!("Verification PASSED: {ok_count}/{expected_count} hooks resolved uniquely.");
        Ok(())
    } else {
        Err("one or more stereo hooks did not uniquely resolve on this binary".to_string())
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Acquires a per-user named mutex so auto-start never spawns duplicate watchers.
/// Returns `Some(handle)` if we own the mutex, or `None` if another watcher is already running.
fn acquire_single_instance() -> Option<HANDLE> {
    let name = wide_z(SINGLE_INSTANCE_MUTEX);
    let h = unsafe { CreateMutexW(core::ptr::null_mut(), FALSE, name.as_ptr()) };
    if h.is_null() {
        return None;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(h) };
        return None;
    }
    Some(h)
}

fn get_process_path(pid: u32) -> Option<PathBuf> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if h.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as DWORD;
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size) };
    unsafe { CloseHandle(h) };
    if ok == FALSE || size == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..size as usize],
    )))
}

/// Returns true if `exe_path` belongs to a Discord Phoenix installation (never Electron Discord).
/// Supports Official Discord Phoenix 2.0 (Stable, PTB, Canary) and Legacy Beta builds.
fn is_phoenix_discord_exe(exe_path: &Path) -> bool {
    let Some(dir) = exe_path.parent() else {
        return false;
    };
    dir.join("discord_media_core.dll").is_file()
        || dir.join("Discord Phoenix Crash Handler.exe").is_file()
        || dir.join("discord_media.exe").is_file()
}

fn is_discord_client_exe_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("Discord.exe")
        || name.eq_ignore_ascii_case("DiscordPTB.exe")
        || name.eq_ignore_ascii_case("DiscordCanary.exe")
}

struct TargetProcess {
    pid: u32,
    label: String,
}

fn find_phoenix_targets(args: &Args, filter: &ChannelFilter) -> Vec<TargetProcess> {
    if let Some(pid) = args.target_pid {
        let label = get_process_path(pid)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("pid={pid}"));
        return vec![TargetProcess { pid, label }];
    }

    let mut targets = Vec::new();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return targets;
    }

    let mut pe = PROCESSENTRY32W {
        dwSize: core::mem::size_of::<PROCESSENTRY32W>() as DWORD,
        cntUsage: 0,
        th32ProcessID: 0,
        th32DefaultHeapID: 0,
        th32ModuleID: 0,
        cntThreads: 0,
        th32ParentProcessID: 0,
        pcPriClassBase: 0,
        dwFlags: 0,
        szExeFile: [0u16; 260],
    };

    if unsafe { Process32FirstW(snap, &mut pe) } != FALSE {
        loop {
            let name = utf16_z_to_string(&pe.szExeFile);
            let pid = pe.th32ProcessID;
            if !args.in_process_only && name.eq_ignore_ascii_case("discord_media.exe") {
                let allow = match get_process_path(pid) {
                    Some(ref p) => {
                        let same_launch_dir = args
                            .launch_path
                            .as_ref()
                            .and_then(|lp| lp.parent())
                            .zip(p.parent())
                            .map(|(a, b)| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()))
                            .unwrap_or(false);
                        same_launch_dir || filter.matches_path(p)
                    }
                    None => filter.is_all(),
                };
                if allow {
                    targets.push(TargetProcess {
                        pid,
                        label: "discord_media.exe (out-of-process)".to_string(),
                    });
                }
            } else if !args.oop_only && is_discord_client_exe_name(&name) {
                if let Some(path) = get_process_path(pid) {
                    let matches_launch = args
                        .launch_path
                        .as_ref()
                        .map(|lp| lp.to_string_lossy().eq_ignore_ascii_case(&path.to_string_lossy()))
                        .unwrap_or(false);
                    if is_phoenix_discord_exe(&path) && (matches_launch || filter.matches_path(&path)) {
                        targets.push(TargetProcess {
                            pid,
                            label: format!("{name} (Phoenix: {})", path.display()),
                        });
                    }
                }
            }
            if unsafe { Process32NextW(snap, &mut pe) } == FALSE {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };
    targets
}

fn is_module_loaded(pid: u32, module_name: &str) -> bool {
    const ERROR_BAD_LENGTH: DWORD = 24;
    let mut snap = INVALID_HANDLE_VALUE;
    for _ in 0..8 {
        snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
        if snap != INVALID_HANDLE_VALUE && !snap.is_null() {
            break;
        }
        if unsafe { GetLastError() } == ERROR_BAD_LENGTH {
            thread::sleep(Duration::from_millis(40));
            continue;
        }
        return false;
    }
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return false;
    }
    let mut me = MODULEENTRY32W {
        dwSize: core::mem::size_of::<MODULEENTRY32W>() as DWORD,
        th32ModuleID: 0,
        th32ProcessID: 0,
        GlblcntUsage: 0,
        ProccntUsage: 0,
        modBaseAddr: core::ptr::null_mut(),
        modBaseSize: 0,
        hModule: core::ptr::null_mut(),
        szModule: [0u16; 256],
        szExePath: [0u16; 260],
    };

    let mut found = false;
    if unsafe { Module32FirstW(snap, &mut me) } != FALSE {
        loop {
            let name = utf16_z_to_string(&me.szModule);
            if name.eq_ignore_ascii_case(module_name) {
                found = true;
                break;
            }
            if unsafe { Module32NextW(snap, &mut me) } == FALSE {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };
    found
}

fn load_dll_into_pid(pid: u32, dll_path: &Path) -> Result<(), String> {
    let access = PROCESS_CREATE_THREAD
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ
        | PROCESS_QUERY_INFORMATION;

    let hproc = unsafe { OpenProcess(access, FALSE, pid) };
    if hproc.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!(
            "OpenProcess(pid={pid}) failed (Win32 error {err}); try matching elevation level"
        ));
    }

    let wide_path: Vec<u16> = dll_path
        .as_os_str()
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();
    let byte_len = wide_path.len() * 2;

    let remote_buf = unsafe {
        VirtualAllocEx(
            hproc,
            core::ptr::null_mut(),
            byte_len,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote_buf.is_null() {
        let err = unsafe { GetLastError() };
        unsafe { CloseHandle(hproc) };
        return Err(format!("VirtualAllocEx failed (Win32 error {err})"));
    }

    let mut written: usize = 0;
    let ok = unsafe {
        WriteProcessMemory(
            hproc,
            remote_buf,
            wide_path.as_ptr() as *const c_void,
            byte_len,
            &mut written,
        )
    };
    if ok == FALSE || written != byte_len {
        let err = unsafe { GetLastError() };
        unsafe {
            VirtualFreeEx(hproc, remote_buf, 0, MEM_RELEASE);
            CloseHandle(hproc);
        }
        return Err(format!("WriteProcessMemory failed (Win32 error {err})"));
    }

    let k32_name = wide_z("kernel32.dll");
    let k32 = unsafe { GetModuleHandleW(k32_name.as_ptr()) };
    let load_lib_w = unsafe { GetProcAddress(k32, b"LoadLibraryW\0".as_ptr()) };
    if load_lib_w.is_null() {
        unsafe {
            VirtualFreeEx(hproc, remote_buf, 0, MEM_RELEASE);
            CloseHandle(hproc);
        }
        return Err("failed to resolve kernel32!LoadLibraryW".to_string());
    }

    let hthread = unsafe {
        CreateRemoteThread(
            hproc,
            core::ptr::null_mut(),
            0,
            load_lib_w,
            remote_buf,
            0,
            core::ptr::null_mut(),
        )
    };
    if hthread.is_null() {
        let err = unsafe { GetLastError() };
        unsafe {
            VirtualFreeEx(hproc, remote_buf, 0, MEM_RELEASE);
            CloseHandle(hproc);
        }
        return Err(format!("CreateRemoteThread failed (Win32 error {err})"));
    }

    let wait = unsafe { WaitForSingleObject(hthread, 10_000) };
    let mut exit_code: DWORD = 0;
    unsafe { GetExitCodeThread(hthread, &mut exit_code) };

    unsafe {
        CloseHandle(hthread);
        VirtualFreeEx(hproc, remote_buf, 0, MEM_RELEASE);
        CloseHandle(hproc);
    }

    if wait != WAIT_OBJECT_0 {
        return Err(format!("LoadLibraryW remote thread timed out (wait={wait})"));
    }
    // GetExitCodeThread returns only the low 32 bits of the 64-bit HMODULE returned by
    // LoadLibraryW; verify via module list before treating exit_code == 0 as a failure.
    if exit_code == 0 && !is_module_loaded(pid, HOOK_DLL_NAME) {
        return Err("LoadLibraryW returned NULL in target process".to_string());
    }
    Ok(())
}

fn tail_log(log_path: &Path, offset: &mut u64) {
    let Ok(mut f) = File::open(log_path) else {
        return;
    };
    let Ok(meta) = f.metadata() else {
        return;
    };
    let len = meta.len();
    if len < *offset {
        *offset = 0;
    }
    if len == *offset {
        return;
    }
    if f.seek(SeekFrom::Start(*offset)).is_ok() {
        let mut buf = String::new();
        if f.read_to_string(&mut buf).is_ok() && !buf.is_empty() {
            for line in buf.lines() {
                println!("  [hook] {line}");
            }
            *offset = len;
        }
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            attach_cli_console(false);
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    if args.show_help {
        attach_cli_console(false);
        print_help();
        return;
    }

    if args.show_version {
        attach_cli_console(false);
        println!("phoenix-stereo v{}", updater::APP_VERSION);
        return;
    }

    if args.check_update {
        attach_cli_console(false);
        println!(
            "Checking {} for updates (installed: v{})...",
            updater::GITHUB_REPO_URL,
            updater::APP_VERSION
        );
        match updater::check_for_update() {
            UpdateCheckResult::UpdateAvailable(info) => {
                println!(
                    "UPDATE AVAILABLE [{}]: {} -> {}",
                    info.importance.label(),
                    info.current_version,
                    info.latest_version
                );
                if let Some(ref msg) = info.message {
                    println!("What's new  : {msg}");
                }
                println!("Release page: {}", info.release_url);
            }
            UpdateCheckResult::UpToDate => {
                println!("Up to date (v{}).", updater::APP_VERSION);
            }
            UpdateCheckResult::NoReleaseYet => {
                println!("No published release found yet on GitHub.");
            }
            UpdateCheckResult::Error(e) => {
                eprintln!("Update check failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(ref bin) = args.verify_path {
        attach_cli_console(false);
        if let Err(e) = verify_binary(bin) {
            eprintln!("Verification FAILED: {e}");
            std::process::exit(1);
        }
        return;
    }

    // Only attach/show a console when explicitly requested via CLI flags (`--console`, `--once`, etc.),
    // never during silent background / auto-start execution.
    let cli_output = if args.silent_mode {
        false
    } else if args.console_mode {
        attach_cli_console(true)
    } else if args.once || args.target_pid.is_some() {
        attach_cli_console(false)
    } else {
        false
    };

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    // Clean up previous DLL/EXE backups after a 1-click in-app update, and auto-apply any
    // pending staged update directly in pure Rust before attaching to Discord Phoenix.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    updater::cleanup_old_backups(&exe_dir);
    if updater::staged_update_version(&exe_dir).is_some()
        && updater::apply_staged_update(&exe_dir, false).is_ok()
    {
        let mut cmd = Command::new(exe_dir.join("phoenix-stereo.exe"));
        cmd.args(env::args_os().skip(1)).current_dir(&exe_dir);
        if !cli_output {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.spawn();
        return;
    }

    let channel_filter = if let Some(ref csv) = args.channels {
        ChannelFilter::parse(csv)
    } else if args.stable_only {
        ChannelFilter::stable_only()
    } else if args.all_channels {
        ChannelFilter::all()
    } else {
        load_saved_channel_filter(&exe_dir).unwrap_or_else(ChannelFilter::all)
    };

    let dll_path = exe_dir.join(HOOK_DLL_NAME);
    if !dll_path.is_file() {
        if cli_output {
            eprintln!(
                "Error: {} not found next to phoenix-stereo.exe ({})",
                HOOK_DLL_NAME,
                dll_path.display()
            );
        }
        std::process::exit(1);
    }

    // Preserve user's saved in-app UI settings/position unless --reset-config or explicit CLI flags are passed.
    let ini_path = exe_dir.join("phoenix_stereo.ini");
    let mut cfg = if !args.overrides.reset_config {
        fs::read_to_string(&ini_path)
            .map(|t| StereoConfig::from_ini(&t))
            .unwrap_or_default()
    } else {
        StereoConfig::default()
    };
    args.overrides.apply(&mut cfg);

    if let Err(e) = fs::write(&ini_path, cfg.to_ini()) {
        if cli_output {
            eprintln!("Error: failed to write {}: {e}", ini_path.display());
        }
        std::process::exit(1);
    }

    if let Some(ref launch) = args.launch_path {
        if cli_output {
            println!("Launching Discord Phoenix: {}", launch.display());
        }
        let mut cmd = Command::new(launch);
        if args.in_process_only {
            cmd.env("LIBDISCORD_MEDIA_MODE", "in_process");
        } else if args.oop_only {
            cmd.env("LIBDISCORD_MEDIA_MODE", "oop");
        }
        if let Err(e) = cmd.spawn() {
            if cli_output {
                eprintln!("Error: failed to launch {}: {e}", launch.display());
            }
            std::process::exit(1);
        }
    }

    // Single-instance guard for persistent watch mode (skipped for --once / --pid).
    let mut instance_guard = if !args.once && args.target_pid.is_none() {
        match acquire_single_instance() {
            Some(h) => Some(h),
            None => {
                if cli_output {
                    println!(
                        "Phoenix Stereo background watcher is already running (config updated in phoenix_stereo.ini)."
                    );
                }
                return;
            }
        }
    } else {
        None
    };

    let log_path = exe_dir.join("phoenix_stereo.log");
    let mut log_offset = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    let target_desc = if let Some(pid) = args.target_pid {
        format!("PID {pid}")
    } else if args.oop_only {
        format!("discord_media.exe (channels: {})", channel_filter.to_csv())
    } else if args.in_process_only {
        format!("Discord Phoenix ({})", channel_filter.to_csv())
    } else {
        format!("Discord Phoenix [{}] + discord_media.exe", channel_filter.to_csv())
    };

    if cli_output {
        let ui_desc = if !cfg.ui_enabled {
            "OFF".to_string()
        } else if cfg.ui_minimized {
            format!("ON ({} · minimized pill · Alt+Shift+S)", cfg.ui_theme.label())
        } else {
            format!("ON ({} · expanded · Alt+Shift+S)", cfg.ui_theme.label())
        };

        println!("============================================================");
        println!(" Discord Phoenix Stereo Enabler v{}", updater::APP_VERSION);
        println!(" Credits: 99f9 (https://github.com/99f9/PhoenixStereo)");
        println!("============================================================");
        println!("  Target process : {target_desc}");
        println!("  Hook DLL       : {}", dll_path.display());
        println!("  Config file    : {}", ini_path.display());
        let br_desc = if cfg.bitrate_kbps == 0 {
            "auto (Discord slider)".to_string()
        } else {
            format!("{} kbps", cfg.bitrate_kbps)
        };
        println!(
            "  Audio          : stereo={} | bitrate={br_desc} | gain={:+} dB | gate={}x | cbr={} | celt={} | music={} | fb={} | c={} | {}b",
            if cfg.enabled { "ON" } else { "OFF" },
            cfg.gain_db,
            normalize_gate_boost_x(cfg.gate_boost_x),
            cfg.cbr,
            cfg.force_celt,
            cfg.music_signal,
            cfg.fullband,
            cfg.complexity,
            cfg.lsb_depth
        );
        println!("  Overlay UI     : {ui_desc}");
        println!("------------------------------------------------------------");
    }

    let mut attached: HashSet<u32> = HashSet::new();
    let mut announced_wait = false;

    loop {
        let targets = find_phoenix_targets(&args, &channel_filter);
        if targets.is_empty() && !announced_wait {
            if cli_output {
                println!("Waiting for Discord Phoenix ({target_desc}) to start...");
            }
            announced_wait = true;
        }

        // Prune exited PIDs so restarting Discord Phoenix re-attaches automatically.
        let live_pids: HashSet<u32> = targets.iter().map(|t| t.pid).collect();
        attached.retain(|pid| live_pids.contains(pid));

        for target in &targets {
            let pid = target.pid;
            if attached.contains(&pid) {
                continue;
            }
            announced_wait = false;
            if is_module_loaded(pid, HOOK_DLL_NAME) {
                if cli_output {
                    println!(
                        "[+] {} (pid={pid}) already has {HOOK_DLL_NAME} loaded.",
                        target.label
                    );
                }
                attached.insert(pid);
                continue;
            }

            // Brief delay on freshly spawned processes so CRT/loader finishes initializing.
            thread::sleep(Duration::from_millis(300));
            match load_dll_into_pid(pid, &dll_path) {
                Ok(()) => {
                    if cli_output {
                        println!(
                            "[+] Attached to {} (pid={pid}). Rejoin your voice channel to activate stereo!",
                            target.label
                        );
                    }
                    attached.insert(pid);
                }
                Err(e) => {
                    if cli_output {
                        eprintln!("[!] Failed to attach to {} (pid={pid}): {e}", target.label);
                    }
                }
            }
        }

        if cli_output {
            tail_log(&log_path, &mut log_offset);
        }

        // Self-restart cleanly when a 1-click in-app update writes `restart_watcher.flag`
        // (or stages `pending_update\`), preserving our elevation level and mode.
        let restart_flag = exe_dir.join("restart_watcher.flag");
        if restart_flag.exists() || updater::staged_update_version(&exe_dir).is_some() {
            if updater::staged_update_version(&exe_dir).is_some() {
                let _ = updater::apply_staged_update(&exe_dir, false);
            }
            let _ = fs::remove_file(&restart_flag);
            if let Some(h) = instance_guard.take() {
                unsafe { CloseHandle(h) };
            }
            let mut cmd = Command::new(exe_dir.join("phoenix-stereo.exe"));
            cmd.current_dir(&exe_dir);
            if let Some(ref csv) = args.channels {
                cmd.arg("--channels").arg(csv);
            } else if args.stable_only {
                cmd.arg("--stable-only");
            } else if args.all_channels {
                cmd.arg("--all-channels");
            }
            if args.oop_only {
                cmd.arg("--oop-only");
            } else if args.in_process_only {
                cmd.arg("--in-process-only");
            }
            if cli_output {
                cmd.arg("--console");
            } else {
                if args.silent_mode {
                    cmd.arg("--silent");
                }
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let _ = cmd.spawn();
            return;
        }

        if args.once {
            if cli_output {
                for _ in 0..10 {
                    thread::sleep(Duration::from_millis(250));
                    tail_log(&log_path, &mut log_offset);
                }
            }
            break;
        }
        let poll_ms = if cli_output {
            250
        } else if !attached.is_empty() {
            1500
        } else {
            750
        };
        thread::sleep(Duration::from_millis(poll_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_filter_parses_and_isolates_builds() {
        let stable_p = Path::new(r"C:\Users\u\AppData\Local\Discord\phoenix-2.0.101652\Discord.exe");
        let canary_p = Path::new(r"C:\Users\u\AppData\Local\DiscordCanary\phoenix-2.0.101828\DiscordCanary.exe");
        let ptb_p = Path::new(r"C:\Users\u\AppData\Local\DiscordPTB\phoenix-2.0.101505\DiscordPTB.exe");
        let beta_p = Path::new(r"C:\Users\u\AppData\Local\DiscordPhoenix\app\Discord.exe");
        let electron_p = Path::new(r"C:\Users\u\AppData\Local\Discord\app-1.0.9271\Discord.exe");

        let only_canary = ChannelFilter::parse("canary");
        assert_eq!(only_canary.to_csv(), "canary");
        assert!(only_canary.matches_path(canary_p));
        assert!(!only_canary.matches_path(stable_p));
        assert!(!only_canary.matches_path(ptb_p));
        assert!(!only_canary.matches_path(beta_p));
        assert!(!only_canary.matches_path(electron_p));

        let multi = ChannelFilter::parse("stable, ptb");
        assert_eq!(multi.to_csv(), "stable,ptb");
        assert!(multi.matches_path(stable_p));
        assert!(multi.matches_path(ptb_p));
        assert!(!multi.matches_path(canary_p));
        assert!(!multi.matches_path(electron_p));

        let all = ChannelFilter::parse("all");
        assert!(all.is_all());
        assert_eq!(all.to_csv(), "all");
        assert!(all.matches_path(stable_p));
        assert!(all.matches_path(canary_p));
        assert!(all.matches_path(ptb_p));
        assert!(all.matches_path(beta_p));
        assert!(!all.matches_path(electron_p));
    }
}
