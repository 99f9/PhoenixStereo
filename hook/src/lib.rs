//! Discord Phoenix Stereo Audio Hook DLL (`phoenix_stereo_hook.dll`).
//!
//! Hooks nine verified entry points inside `discord_media_core.dll` (Official Discord Phoenix 2.0)
//! or `Discord.exe` / `discord_media.exe` (Legacy Beta / out-of-process mode) and hosts an
//! optional native Tokyo Night docked overlay UI owned by Discord Phoenix's main window:
//!   1. `AudioDeviceManager::open_device`   -> forces `capture_format.channels` (+0x73c / +0x74c) 1 -> 2
//!   2. `AudioDeviceManager::reopen_device` -> forces `capture_format.channels` (+0x73c / +0x74c) 1 -> 2
//!   3. `Conn::set_codecs`                  -> forces `selection.stereo_send = true` (+0x58)
//!   4. `OpusEncoder::new`                  -> guarantees stereo (2ch + OPUS_APPLICATION_AUDIO)
//!   5. `opus_encoder_create`               -> applies bitrate/CBR/CELT/Music/Fullband/DTX/C10/24-bit
//!   6. `opus_encoder_ctl`                  -> prevents runtime downgrades of stereo/bitrate/mode ctls
//!   7. `VoiceProcessingStage::configure`   -> forces `multi_channel_capture = true` (+0x67b)
//!   8. `AudioProcessing::process_capture`  -> preserves L/R separation if APM/Krisp collapses stereo
//!   9. `opus_encode_float`                 -> live mid-call CTL re-apply & L/R stereo telemetry

mod trampoline;
mod ui;
mod win32;

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use phoenix_stereo_shared::{
    calc_stolen_len, opus, parse_pe64_text, resolve_stereo_hooks,
    updater::{self, UpdateCheckResult, UpdateInfo},
    ResolvedStereo, StereoConfig,
};
use trampoline::InlineHook;
use win32::*;

// ---------------------------------------------------------------------------
// Global hook state & live telemetry atomics
// ---------------------------------------------------------------------------

static DLL_HANDLE: AtomicUsize = AtomicUsize::new(0);
static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);

static ORIG_CONN_SET_CODECS: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODER_NEW: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODER_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODER_CTL: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODE_FLOAT: AtomicUsize = AtomicUsize::new(0);
static ORIG_VOICE_PROC_CONFIGURE: AtomicUsize = AtomicUsize::new(0);
static ORIG_APM_PROCESS_CAPTURE: AtomicUsize = AtomicUsize::new(0);
static ORIG_AUDIO_DEV_OPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_AUDIO_DEV_REOPEN: AtomicUsize = AtomicUsize::new(0);

// Auto-extracted `AudioDeviceManager` capture_format offsets (0x738/0x73c on 2.0, 0x748/0x74c on Beta)
static CAPTURE_SR_OFF: AtomicUsize = AtomicUsize::new(0x748);
static CAPTURE_CH_OFF: AtomicUsize = AtomicUsize::new(0x74c);

static APM_FRAME_COUNTER: AtomicU64 = AtomicU64::new(0);
static APM_RESTORED_COUNT: AtomicU64 = AtomicU64::new(0);
static OPUS_FRAME_COUNTER: AtomicU64 = AtomicU64::new(0);

// Config generation counter for lock-free live mid-call Opus CTL updates on the audio thread
static CONFIG_GEN: AtomicU64 = AtomicU64::new(1);
static LAST_APPLIED_GEN: AtomicU64 = AtomicU64::new(0);
// Lock-free linear gain multiplier for built-in dB volume booster (1.0 = 0 dB)
static GAIN_MULT_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0f32

#[inline]
fn db_to_linear(db: i16) -> f32 {
    if db == 0 {
        1.0
    } else {
        10.0f32.powf((db as f32) / 20.0)
    }
}

#[inline]
fn soft_limit(v: f32) -> f32 {
    let a = v.abs();
    if a <= 0.985 {
        v
    } else {
        v.signum() * (0.985 + 0.015 * ((a - 0.985) / 0.015).tanh())
    }
}

// Live telemetry read by the overlay UI timer (lock-free)
static LAST_ENCODE_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_PEAK_L: AtomicU32 = AtomicU32::new(0);
static LAST_PEAK_R: AtomicU32 = AtomicU32::new(0);
static LAST_CAPTURE_CH: AtomicU32 = AtomicU32::new(0);
static LAST_FRAME_BYTES: AtomicU32 = AtomicU32::new(0);
static LAST_TOC: AtomicU32 = AtomicU32::new(0);
static LAST_TRUE_STEREO: AtomicBool = AtomicBool::new(true);

static INSTALLED_HOOKS: OnceLock<Mutex<Vec<InlineHook>>> = OnceLock::new();
static DLL_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());
static CONFIG_CACHE: OnceLock<Mutex<StereoConfig>> = OnceLock::new();
static UPDATE_INFO: OnceLock<UpdateInfo> = OnceLock::new();
static UPDATE_READY: AtomicBool = AtomicBool::new(false);

// Lock-free tracker of stereo (2-channel) OpusEncoder* pointers so ctl overrides
// never touch unrelated 1-channel encoders (e.g., voice-message / clip recorders).
const MAX_TRACKED_ENCODERS: usize = 64;
static STEREO_ENCODERS: [AtomicUsize; MAX_TRACKED_ENCODERS] =
    [const { AtomicUsize::new(0) }; MAX_TRACKED_ENCODERS];
static STEREO_ENCODER_NEXT: AtomicUsize = AtomicUsize::new(0);

fn track_stereo_encoder(st: *mut c_void) {
    let addr = st as usize;
    if addr == 0 {
        return;
    }
    for slot in &STEREO_ENCODERS {
        if slot.load(Ordering::Relaxed) == addr {
            return;
        }
    }
    let idx = STEREO_ENCODER_NEXT.fetch_add(1, Ordering::Relaxed) % MAX_TRACKED_ENCODERS;
    STEREO_ENCODERS[idx].store(addr, Ordering::Release);
}

fn is_tracked_stereo_encoder(st: *mut c_void) -> bool {
    let addr = st as usize;
    if addr == 0 {
        return false;
    }
    STEREO_ENCODERS
        .iter()
        .any(|slot| slot.load(Ordering::Acquire) == addr)
}

// ---------------------------------------------------------------------------
// Logging, config persistence & UI bridge
// ---------------------------------------------------------------------------

fn init_dll_dir(hmodule: HMODULE) -> PathBuf {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(hmodule, buf.as_mut_ptr(), buf.len() as DWORD) } as usize;
    if len > 0 && len < buf.len() {
        let s = String::from_utf16_lossy(&buf[..len]);
        let mut p = PathBuf::from(s);
        p.pop();
        return p;
    }
    std::env::temp_dir()
}

fn log_line(msg: &str) {
    let _guard = LOG_LOCK.lock();
    let dir = match DLL_DIR.get() {
        Some(d) => d,
        None => return,
    };
    let path = dir.join("phoenix_stereo.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let pid = unsafe { GetCurrentProcessId() };
        let _ = writeln!(f, "[{secs}][pid={pid}] {msg}");
    }
}

fn reload_config() -> StereoConfig {
    let mut cfg = StereoConfig::default();
    if let Some(dir) = DLL_DIR.get() {
        let path = dir.join("phoenix_stereo.ini");
        if let Ok(text) = std::fs::read_to_string(path) {
            cfg = StereoConfig::from_ini(&text);
        }
    }
    GAIN_MULT_BITS.store(db_to_linear(cfg.gain_db).to_bits(), Ordering::Release);
    let lock = CONFIG_CACHE.get_or_init(|| Mutex::new(cfg.clone()));
    if let Ok(mut guard) = lock.lock() {
        if *guard != cfg {
            *guard = cfg.clone();
            CONFIG_GEN.fetch_add(1, Ordering::Release);
        }
    }
    cfg
}

pub(crate) fn get_config() -> StereoConfig {
    if let Some(lock) = CONFIG_CACHE.get() {
        if let Ok(guard) = lock.lock() {
            return guard.clone();
        }
    }
    StereoConfig::default()
}

pub(crate) fn update_config(cfg: StereoConfig) {
    let mut changed_ctl = false;
    let mut changed_gain = false;
    let lock = CONFIG_CACHE.get_or_init(|| Mutex::new(cfg.clone()));
    if let Ok(mut guard) = lock.lock() {
        changed_ctl = guard.enabled != cfg.enabled
            || guard.cbr != cfg.cbr
            || guard.force_celt != cfg.force_celt
            || guard.music_signal != cfg.music_signal
            || guard.fullband != cfg.fullband
            || guard.disable_dtx != cfg.disable_dtx
            || guard.complexity != cfg.complexity
            || guard.lsb_depth != cfg.lsb_depth
            || guard.apm_stereo_guard != cfg.apm_stereo_guard;
        changed_gain = guard.gain_db != cfg.gain_db;
        *guard = cfg.clone();
    }

    GAIN_MULT_BITS.store(db_to_linear(cfg.gain_db).to_bits(), Ordering::Release);

    if let Some(dir) = DLL_DIR.get() {
        let path = dir.join("phoenix_stereo.ini");
        let _ = std::fs::write(path, cfg.to_ini());
    }

    if changed_ctl {
        CONFIG_GEN.fetch_add(1, Ordering::Release);
    }
    if changed_ctl || changed_gain {
        log_line(&format!(
            "UI config updated: enabled={} bitrate={} gain={:+}dB cbr={} celt={} music={} fullband={} dtx_off={} c={} lsb={} apm_guard={}",
            cfg.enabled,
            opus::FIXED_BITRATE_BPS,
            cfg.gain_db,
            cfg.cbr,
            cfg.force_celt,
            cfg.music_signal,
            cfg.fullband,
            cfg.disable_dtx,
            cfg.complexity,
            cfg.lsb_depth,
            cfg.apm_stereo_guard
        ));
    }
}

pub(crate) fn available_update() -> Option<UpdateInfo> {
    if UPDATE_READY.load(Ordering::Acquire) {
        UPDATE_INFO.get().cloned()
    } else {
        None
    }
}

unsafe extern "system" fn update_check_thread(_param: *mut c_void) -> DWORD {
    match updater::check_for_update() {
        UpdateCheckResult::UpdateAvailable(info) => {
            log_line(&format!(
                "Update available: {} -> {} ({})",
                info.current_version, info.latest_version, info.release_url
            ));
            let _ = UPDATE_INFO.set(info);
            UPDATE_READY.store(true, Ordering::Release);
        }
        UpdateCheckResult::UpToDate => {
            log_line(&format!(
                "Update check: up to date (v{})",
                updater::APP_VERSION
            ));
        }
        UpdateCheckResult::NoReleaseYet => {
            log_line("Update check: no published GitHub release found yet.");
        }
        UpdateCheckResult::Error(e) => {
            log_line(&format!("Update check skipped: {e}"));
        }
    }
    0
}

pub(crate) fn read_telemetry() -> ui::TelemetrySnapshot {
    let now = unsafe { GetTickCount64() };
    let last_tick = LAST_ENCODE_TICK.load(Ordering::Acquire);
    let active = last_tick != 0 && now.saturating_sub(last_tick) < 1200;
    ui::TelemetrySnapshot {
        active,
        true_stereo: LAST_TRUE_STEREO.load(Ordering::Relaxed),
        capture_ch: LAST_CAPTURE_CH.load(Ordering::Relaxed),
        frame_bytes: LAST_FRAME_BYTES.load(Ordering::Relaxed),
        toc: LAST_TOC.load(Ordering::Relaxed) as u8,
        peak_l: f32::from_bits(LAST_PEAK_L.load(Ordering::Relaxed)),
        peak_r: f32::from_bits(LAST_PEAK_R.load(Ordering::Relaxed)),
        apm_restored: APM_RESTORED_COUNT.load(Ordering::Relaxed),
    }
}

// ---------------------------------------------------------------------------
// Function pointer types (exact Win64 ABIs verified via disassembly)
// ---------------------------------------------------------------------------

type FnConnSetCodecs =
    unsafe extern "C" fn(conn: *mut u8, selection: *mut u8, a3: usize, a4: usize, a5: u32);
type FnOpusEncoderNew =
    unsafe extern "C" fn(out: *mut u8, pt: u8, stereo_enum: u8, cfg: *const u8) -> *mut u8;
type FnOpusEncoderCreate =
    unsafe extern "C" fn(fs: i32, channels: i32, application: i32, error: *mut i32) -> *mut c_void;
type FnOpusEncoderCtl =
    unsafe extern "C" fn(st: *mut c_void, request: i32, arg1: usize, arg2: usize) -> i32;
type FnOpusEncodeFloat = unsafe extern "C" fn(
    st: *mut c_void,
    pcm: *const f32,
    frame_size: i32,
    data: *mut u8,
    max_data_bytes: i32,
) -> i32;
type FnVoiceProcConfigure = unsafe extern "C" fn(
    out: *mut u8,
    stage: *mut u8,
    capture_channels: usize,
    sample_rate_enum: u8,
) -> *mut u8;
type FnApmProcessCapture = unsafe extern "C" fn(
    out: *mut u8,
    apm: *mut u8,
    samples_ptr: *mut f32,
    samples_len: usize,
    meta: *const u8,
) -> *mut u8;
type FnAudioDevOpen = unsafe extern "C" fn(this: *mut u8, dir: u8);
type FnAudioDevReopen =
    unsafe extern "C" fn(this: *mut u8, dir: u8, a3: usize, a4: usize);

// ---------------------------------------------------------------------------
// Shared Opus CTL applier (used at encoder creation AND live mid-call)
// ---------------------------------------------------------------------------

unsafe fn apply_opus_ctls(ctl: FnOpusEncoderCtl, st: *mut c_void, cfg: &StereoConfig) -> String {
    let mut s = String::new();
    let force_ch = if cfg.enabled { 2 } else { opus::OPUS_AUTO };
    let r_ch = unsafe { ctl(st, opus::OPUS_SET_FORCE_CHANNELS, force_ch, 0) };
    s.push_str(&format!(
        "force_ch={}({r_ch})",
        if cfg.enabled { "2" } else { "auto" }
    ));

    let br = opus::FIXED_BITRATE_BPS as usize;
    let r_br = unsafe { ctl(st, opus::OPUS_SET_BITRATE, br, 0) };
    s.push_str(&format!(" bitrate={br}({r_br})"));

    let vbr = if cfg.cbr { 0 } else { 1 };
    let r_vbr = unsafe { ctl(st, opus::OPUS_SET_VBR, vbr, 0) };
    s.push_str(&format!(" cbr={}({r_vbr})", if cfg.cbr { 1 } else { 0 }));

    let mode = if cfg.force_celt {
        opus::MODE_CELT_ONLY
    } else {
        opus::OPUS_AUTO
    };
    let r_mode = unsafe { ctl(st, opus::OPUS_SET_FORCE_MODE, mode, 0) };
    s.push_str(&format!(" celt={}({r_mode})", if cfg.force_celt { 1 } else { 0 }));

    let sig = if cfg.music_signal {
        opus::OPUS_SIGNAL_MUSIC
    } else {
        opus::OPUS_AUTO
    };
    let r_sig = unsafe { ctl(st, opus::OPUS_SET_SIGNAL, sig, 0) };
    s.push_str(&format!(" music={}({r_sig})", if cfg.music_signal { 1 } else { 0 }));

    let bw = if cfg.fullband {
        opus::OPUS_BANDWIDTH_FULLBAND
    } else {
        opus::OPUS_AUTO
    };
    let r_bw1 = unsafe { ctl(st, opus::OPUS_SET_MAX_BANDWIDTH, bw, 0) };
    let r_bw2 = unsafe { ctl(st, opus::OPUS_SET_BANDWIDTH, bw, 0) };
    s.push_str(&format!(
        " fullband={}({r_bw1},{r_bw2})",
        if cfg.fullband { 1 } else { 0 }
    ));

    let dtx = if cfg.disable_dtx { 0 } else { 1 };
    let r_dtx = unsafe { ctl(st, opus::OPUS_SET_DTX, dtx, 0) };
    s.push_str(&format!(" dtx={dtx}({r_dtx})"));

    let comp = cfg.complexity.min(10) as usize;
    let r_comp = unsafe { ctl(st, opus::OPUS_SET_COMPLEXITY, comp, 0) };
    let lsb = cfg.lsb_depth.clamp(8, 24) as usize;
    let r_lsb = unsafe { ctl(st, opus::OPUS_SET_LSB_DEPTH, lsb, 0) };
    s.push_str(&format!(" comp={comp}({r_comp}) lsb={lsb}({r_lsb})"));

    if cfg.force_celt {
        let _ = unsafe { ctl(st, opus::OPUS_SET_INBAND_FEC, 0, 0) };
    }
    s
}

// ---------------------------------------------------------------------------
// Detours
// ---------------------------------------------------------------------------

unsafe extern "C" fn detour_conn_set_codecs(
    conn: *mut u8,
    selection: *mut u8,
    a3: usize,
    a4: usize,
    a5: u32,
) {
    let cfg = reload_config();
    if cfg.enabled && !selection.is_null() {
        // Offset +0x58 inside CodecSelection is `stereo_send: bool`.
        let stereo_ptr = unsafe { selection.add(0x58) };
        let prev = unsafe { *stereo_ptr };
        if prev != 1 {
            unsafe { *stereo_ptr = 1 };
            log_line(&format!(
                "Conn::set_codecs: forced stereo_send {prev} -> 1 (bitrate={} cbr={} celt={})",
                opus::FIXED_BITRATE_BPS, cfg.cbr, cfg.force_celt
            ));
        } else {
            log_line("Conn::set_codecs: stereo_send already 1");
        }
    }
    let orig: FnConnSetCodecs =
        unsafe { core::mem::transmute(ORIG_CONN_SET_CODECS.load(Ordering::Acquire)) };
    unsafe { orig(conn, selection, a3, a4, a5) };
}

unsafe extern "C" fn detour_opus_encoder_new(
    out: *mut u8,
    pt: u8,
    stereo_enum: u8,
    cfg_ptr: *const u8,
) -> *mut u8 {
    let cfg = reload_config();
    let effective = if cfg.enabled { 1 } else { stereo_enum };
    log_line(&format!(
        "OpusEncoder::new: pt={pt} stereo_enum={stereo_enum} -> {effective} ({})",
        if effective == 1 { "2ch AUDIO" } else { "1ch VOIP" }
    ));
    let orig: FnOpusEncoderNew =
        unsafe { core::mem::transmute(ORIG_OPUS_ENCODER_NEW.load(Ordering::Acquire)) };
    unsafe { orig(out, pt, effective, cfg_ptr) }
}

unsafe extern "C" fn detour_opus_encoder_create(
    fs: i32,
    channels: i32,
    application: i32,
    error: *mut i32,
) -> *mut c_void {
    let cfg = reload_config();
    let orig_create: FnOpusEncoderCreate =
        unsafe { core::mem::transmute(ORIG_OPUS_ENCODER_CREATE.load(Ordering::Acquire)) };
    let st = unsafe { orig_create(fs, channels, application, error) };

    if !st.is_null() && cfg.enabled && channels == 2 && fs == 48_000 {
        track_stereo_encoder(st);
        LAST_APPLIED_GEN.store(CONFIG_GEN.load(Ordering::Acquire), Ordering::Release);
        let orig_ctl_addr = ORIG_OPUS_ENCODER_CTL.load(Ordering::Acquire);
        if orig_ctl_addr != 0 {
            let ctl: FnOpusEncoderCtl = unsafe { core::mem::transmute(orig_ctl_addr) };
            let applied = unsafe { apply_opus_ctls(ctl, st, &cfg) };
            log_line(&format!(
                "opus_encoder_create: st={st:?} fs={fs} ch={channels} app={application} -> {applied}"
            ));
        }
    } else if !st.is_null() {
        log_line(&format!(
            "opus_encoder_create (passthrough): st={st:?} fs={fs} ch={channels} app={application}"
        ));
    }

    st
}

unsafe extern "C" fn detour_opus_encoder_ctl(
    st: *mut c_void,
    request: i32,
    mut arg1: usize,
    arg2: usize,
) -> i32 {
    let orig_ctl: FnOpusEncoderCtl =
        unsafe { core::mem::transmute(ORIG_OPUS_ENCODER_CTL.load(Ordering::Acquire)) };

    let cfg = get_config();
    if cfg.enabled && is_tracked_stereo_encoder(st) {
        match request {
            opus::OPUS_SET_BITRATE => {
                let target = opus::FIXED_BITRATE_BPS as usize;
                if arg1 != target {
                    log_line(&format!(
                        "opus_encoder_ctl: override OPUS_SET_BITRATE {arg1} -> {target}"
                    ));
                    arg1 = target;
                }
            }
            opus::OPUS_SET_VBR if cfg.cbr => {
                arg1 = 0;
            }
            opus::OPUS_SET_DTX if cfg.disable_dtx => {
                arg1 = 0;
            }
            opus::OPUS_SET_FORCE_CHANNELS => {
                arg1 = 2;
            }
            opus::OPUS_SET_FORCE_MODE if cfg.force_celt => {
                arg1 = opus::MODE_CELT_ONLY;
            }
            opus::OPUS_SET_SIGNAL if cfg.music_signal => {
                arg1 = opus::OPUS_SIGNAL_MUSIC;
            }
            opus::OPUS_SET_MAX_BANDWIDTH | opus::OPUS_SET_BANDWIDTH if cfg.fullband => {
                arg1 = opus::OPUS_BANDWIDTH_FULLBAND;
            }
            opus::OPUS_SET_COMPLEXITY => {
                arg1 = cfg.complexity.min(10) as usize;
            }
            opus::OPUS_SET_LSB_DEPTH => {
                arg1 = cfg.lsb_depth.clamp(8, 24) as usize;
            }
            _ => {}
        }
    }

    unsafe { orig_ctl(st, request, arg1, arg2) }
}

unsafe extern "C" fn detour_voice_processing_configure(
    out: *mut u8,
    stage: *mut u8,
    capture_channels: usize,
    sample_rate_enum: u8,
) -> *mut u8 {
    let cfg = reload_config();
    if cfg.enabled && !stage.is_null() {
        let prev_67b = unsafe { *stage.add(0x67b) };
        let prev_67e = unsafe { *stage.add(0x67e) };
        if capture_channels >= 2 && prev_67b == 0 {
            unsafe { *stage.add(0x67b) = 1 };
            log_line(&format!(
                "VoiceProcessingStage::configure: ch={capture_channels} sr_enum={sample_rate_enum} collapse_mono={prev_67e} | forced multi_channel_capture 0 -> 1"
            ));
        } else {
            log_line(&format!(
                "VoiceProcessingStage::configure: ch={capture_channels} sr_enum={sample_rate_enum} collapse_mono={prev_67e} multi_ch={prev_67b}"
            ));
        }
    }
    let orig: FnVoiceProcConfigure =
        unsafe { core::mem::transmute(ORIG_VOICE_PROC_CONFIGURE.load(Ordering::Acquire)) };
    unsafe { orig(out, stage, capture_channels, sample_rate_enum) }
}

unsafe fn force_capture_stereo_format(this: *mut u8, dir: u8, site: &str) {
    // dir == 0 is Capture (dir == 1 is Playback).
    // capture_format.sample_rate (u32) + capture_format.channels (u16) offsets are auto-extracted at init.
    if dir != 0 || this.is_null() {
        return;
    }
    let cfg = reload_config();
    if !cfg.enabled {
        return;
    }
    let sr_off = CAPTURE_SR_OFF.load(Ordering::Relaxed);
    let ch_off = CAPTURE_CH_OFF.load(Ordering::Relaxed);
    let sr = unsafe { *(this.add(sr_off) as *const u32) };
    let ch_ptr = unsafe { this.add(ch_off) as *mut u16 };
    let prev_ch = unsafe { *ch_ptr };
    if (8_000..=192_000).contains(&sr) && prev_ch == 1 {
        unsafe { *ch_ptr = 2 };
        LAST_CAPTURE_CH.store(2, Ordering::Relaxed);
        log_line(&format!(
            "{site}(capture): forced capture_format channels 1 -> 2 (sr={sr} Hz, off=+{ch_off:#x})"
        ));
    } else {
        LAST_CAPTURE_CH.store(prev_ch as u32, Ordering::Relaxed);
        log_line(&format!(
            "{site}(capture): capture_format sr={sr} Hz ch={prev_ch} (off=+{ch_off:#x})"
        ));
    }
}

unsafe extern "C" fn detour_audio_dev_open(this: *mut u8, dir: u8) {
    unsafe { force_capture_stereo_format(this, dir, "AudioDeviceManager::open_device") };
    let orig: FnAudioDevOpen =
        unsafe { core::mem::transmute(ORIG_AUDIO_DEV_OPEN.load(Ordering::Acquire)) };
    unsafe { orig(this, dir) };
}

unsafe extern "C" fn detour_audio_dev_reopen(
    this: *mut u8,
    dir: u8,
    a3: usize,
    a4: usize,
) {
    unsafe { force_capture_stereo_format(this, dir, "AudioDeviceManager::reopen_device") };
    let orig: FnAudioDevReopen =
        unsafe { core::mem::transmute(ORIG_AUDIO_DEV_REOPEN.load(Ordering::Acquire)) };
    unsafe { orig(this, dir, a3, a4) };
}

/// Computes `(peak_l, peak_r, peak_diff)` across an interleaved 2-channel f32 buffer.
#[inline]
fn stereo_metrics(interleaved: &[f32]) -> (f32, f32, f32) {
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;
    let mut peak_diff = 0.0f32;
    for chunk in interleaved.chunks_exact(2) {
        let l = chunk[0];
        let r = chunk[1];
        let al = l.abs();
        let ar = r.abs();
        let d = (l - r).abs();
        if al > peak_l {
            peak_l = al;
        }
        if ar > peak_r {
            peak_r = ar;
        }
        if d > peak_diff {
            peak_diff = d;
        }
    }
    (peak_l, peak_r, peak_diff)
}

unsafe extern "C" fn detour_apm_process_capture(
    out: *mut u8,
    apm: *mut u8,
    samples_ptr: *mut f32,
    samples_len: usize,
    meta: *const u8,
) -> *mut u8 {
    let orig: FnApmProcessCapture =
        unsafe { core::mem::transmute(ORIG_APM_PROCESS_CAPTURE.load(Ordering::Acquire)) };

    let cfg = get_config();
    if !cfg.enabled || apm.is_null() || samples_ptr.is_null() {
        return unsafe { orig(out, apm, samples_ptr, samples_len, meta) };
    }

    let capture_ch = unsafe { *(apm.add(0x488) as *const usize) };
    LAST_CAPTURE_CH.store(capture_ch as u32, Ordering::Relaxed);

    let frame_idx = APM_FRAME_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut raw_stereo = [0.0f32; 960];
    let guard_stereo = cfg.apm_stereo_guard && capture_ch == 2 && samples_len == 960;
    let mut in_metrics = (0.0f32, 0.0f32, 0.0f32);

    if guard_stereo {
        let slice = unsafe { core::slice::from_raw_parts(samples_ptr, 960) };
        raw_stereo.copy_from_slice(slice);
        in_metrics = stereo_metrics(&raw_stereo);
    }

    let ret = unsafe { orig(out, apm, samples_ptr, samples_len, meta) };

    let mut out_metrics = (0.0f32, 0.0f32, 0.0f32);
    let mut restored = false;

    if guard_stereo {
        let out_slice = unsafe { core::slice::from_raw_parts_mut(samples_ptr, 960) };
        out_metrics = stereo_metrics(out_slice);
        // If input had real L/R stereo separation and APM/Krisp collapsed it to dual-mono
        // while keeping the audio unmuted (above silence gate), restore the true stereo PCM.
        if in_metrics.2 > 1e-5
            && out_metrics.2 < in_metrics.2 * 0.05
            && (out_metrics.0 > 1e-5 || out_metrics.1 > 1e-5)
        {
            out_slice.copy_from_slice(&raw_stereo);
            restored = true;
            APM_RESTORED_COUNT.fetch_add(1, Ordering::Relaxed);
        }
    }

    if (frame_idx == 0 && capture_ch != 2) || (cfg.verbose_stats && frame_idx % 300 == 0) {
        let restored_total = APM_RESTORED_COUNT.load(Ordering::Relaxed);
        if capture_ch != 2 {
            log_line(&format!(
                "APM [frame={frame_idx}]: WARNING capture_ch={capture_ch} len={samples_len} (Windows capture device is MONO; set to 2-channel 48000 Hz in Windows Sound Settings)"
            ));
        } else {
            log_line(&format!(
                "APM [frame={frame_idx}]: ch=2 len={samples_len} | in(L={:.4} R={:.4} diff={:.4}) out(L={:.4} R={:.4} diff={:.4}) restored_now={restored} total_restored={restored_total}",
                in_metrics.0, in_metrics.1, in_metrics.2,
                out_metrics.0, out_metrics.1, out_metrics.2
            ));
        }
    }

    ret
}

unsafe extern "C" fn detour_opus_encode_float(
    st: *mut c_void,
    pcm: *const f32,
    frame_size: i32,
    data: *mut u8,
    max_data_bytes: i32,
) -> i32 {
    let orig: FnOpusEncodeFloat =
        unsafe { core::mem::transmute(ORIG_OPUS_ENCODE_FLOAT.load(Ordering::Acquire)) };

    let tracked = is_tracked_stereo_encoder(st);

    // Apply live UI/config edits directly on the audio thread owning `st` (lock-free check).
    if tracked {
        let cfg_gen = CONFIG_GEN.load(Ordering::Acquire);
        if cfg_gen != LAST_APPLIED_GEN.load(Ordering::Relaxed) {
            LAST_APPLIED_GEN.store(cfg_gen, Ordering::Release);
            let orig_ctl_addr = ORIG_OPUS_ENCODER_CTL.load(Ordering::Acquire);
            if orig_ctl_addr != 0 {
                let cfg = get_config();
                let ctl: FnOpusEncoderCtl = unsafe { core::mem::transmute(orig_ctl_addr) };
                let applied = unsafe { apply_opus_ctls(ctl, st, &cfg) };
                log_line(&format!("Live Opus update (mid-call): {applied}"));
            }
        }
    }

    let mut metrics = (0.0f32, 0.0f32, 0.0f32);
    let mut frame_idx = 0u64;
    let mut boosted_buf = [0.0f32; 5760];
    let mut effective_pcm = pcm;

    if tracked && !pcm.is_null() && frame_size > 0 && frame_size <= 2880 {
        frame_idx = OPUS_FRAME_COUNTER.fetch_add(1, Ordering::Relaxed);
        let sample_count = (frame_size as usize) * 2;
        let src = unsafe { core::slice::from_raw_parts(pcm, sample_count) };
        let gain = f32::from_bits(GAIN_MULT_BITS.load(Ordering::Relaxed));

        let active_samples: &[f32] = if (gain - 1.0).abs() > 1e-4 {
            for (dst, &s) in boosted_buf[..sample_count].iter_mut().zip(src.iter()) {
                *dst = soft_limit(s * gain);
            }
            effective_pcm = boosted_buf.as_ptr();
            &boosted_buf[..sample_count]
        } else {
            src
        };

        metrics = stereo_metrics(active_samples);
        LAST_PEAK_L.store(metrics.0.to_bits(), Ordering::Relaxed);
        LAST_PEAK_R.store(metrics.1.to_bits(), Ordering::Relaxed);
        // Only update stereo/dual-mono verdict when there is audible signal so silence doesn't flicker UI.
        if metrics.0 > 1e-4 || metrics.1 > 1e-4 {
            LAST_TRUE_STEREO.store(metrics.2 > 1e-4, Ordering::Relaxed);
        }
    }

    let nbytes = unsafe { orig(st, effective_pcm, frame_size, data, max_data_bytes) };

    if tracked && nbytes > 0 && !data.is_null() {
        let toc = unsafe { *data };
        LAST_FRAME_BYTES.store(nbytes as u32, Ordering::Relaxed);
        LAST_TOC.store(toc as u32, Ordering::Relaxed);
        LAST_ENCODE_TICK.store(unsafe { GetTickCount64() }, Ordering::Release);

        if frame_idx == 0 || (frame_idx % 150 == 0 && get_config().verbose_stats) {
            let toc_stereo = (toc & 0x04) != 0;
            let toc_cfg = toc >> 3;
            let verdict = if metrics.0 < 1e-5 && metrics.1 < 1e-5 {
                "SILENCE"
            } else if metrics.2 > 1e-4 {
                "TRUE STEREO (L!=R)"
            } else {
                "DUAL-MONO (L==R)"
            };
            log_line(&format!(
                "opus_encode_float [stats]: frame={frame_size} bytes={nbytes} toc={toc:#04x} (stereo={toc_stereo} cfg={toc_cfg}) | peakL={:.4} peakR={:.4} diffLR={:.4} -> {verdict}",
                metrics.0, metrics.1, metrics.2
            ));
        }
    }

    nbytes
}

// ---------------------------------------------------------------------------
// Module discovery, structural scanning & hook installation
// ---------------------------------------------------------------------------

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

unsafe fn scan_module_stereo(base: *const u8) -> Option<(usize, usize, ResolvedStereo)> {
    if base.is_null() {
        return None;
    }
    let header = unsafe { core::slice::from_raw_parts(base, 4096) };
    let text = parse_pe64_text(header)?;
    let text_len = text.virtual_size.min(text.raw_size);
    if text_len < 0x1000 {
        return None;
    }
    let text_slice = unsafe { core::slice::from_raw_parts(base.add(text.rva), text_len) };
    let resolved = resolve_stereo_hooks(text_slice, text.rva);
    Some((text.rva, text_len, resolved))
}

unsafe fn locate_audio_module() -> Option<(&'static str, *const u8, usize, usize, ResolvedStereo)> {
    let media_core_w = wide_z("discord_media_core.dll");

    // 1. Official Discord Phoenix 2.0: media engine lives in `discord_media_core.dll`.
    let mc = unsafe { GetModuleHandleW(media_core_w.as_ptr()) } as *const u8;
    if !mc.is_null() {
        if let Some((rva, len, res)) = unsafe { scan_module_stereo(mc) } {
            if res.resolved_count() > 0 {
                return Some(("discord_media_core.dll", mc, rva, len, res));
            }
        }
    }

    // 2. Legacy Phoenix Beta / out-of-process `discord_media.exe`: audio engine lives in host module.
    let host = unsafe { GetModuleHandleW(core::ptr::null()) } as *const u8;
    if !host.is_null() {
        if let Some((rva, len, res)) = unsafe { scan_module_stereo(host) } {
            if res.opus_encoder_new.is_some() || res.conn_set_codecs.is_some() {
                return Some(("host module", host, rva, len, res));
            }
        }
    }

    // 3. Official Discord Phoenix 2.0 where `discord_media_core.dll` is loaded lazily after startup.
    log_line("Waiting for discord_media_core.dll to load...");
    for _ in 0..240 {
        unsafe { Sleep(500) };
        let mc = unsafe { GetModuleHandleW(media_core_w.as_ptr()) } as *const u8;
        if !mc.is_null() {
            if let Some((rva, len, res)) = unsafe { scan_module_stereo(mc) } {
                if res.resolved_count() > 0 {
                    return Some(("discord_media_core.dll", mc, rva, len, res));
                }
            }
        }
    }
    None
}

unsafe extern "system" fn init_thread(_param: *mut c_void) -> DWORD {
    if HOOKS_INSTALLED.swap(true, Ordering::AcqRel) {
        return 0;
    }

    let hmod = DLL_HANDLE.load(Ordering::Acquire) as HMODULE;
    let dir = init_dll_dir(hmod);
    let _ = DLL_DIR.set(dir);

    let cfg = reload_config();
    log_line(&format!(
        "=== phoenix_stereo_hook v{} initialized (by 99f9 · https://github.com/99f9) | enabled={} bitrate={} gain={:+}dB cbr={} celt={} music={} fullband={} disable_dtx={} comp={} lsb={} ui={} ===",
        updater::APP_VERSION,
        cfg.enabled,
        opus::FIXED_BITRATE_BPS,
        cfg.gain_db,
        cfg.cbr,
        cfg.force_celt,
        cfg.music_signal,
        cfg.fullband,
        cfg.disable_dtx,
        cfg.complexity,
        cfg.lsb_depth,
        cfg.ui_enabled
    ));

    // Start overlay UI and async update check immediately so the Tokyo Night pill appears
    // even if `discord_media_core.dll` is loaded lazily after Discord Phoenix launches.
    if cfg.ui_enabled {
        ui::start_ui_thread(hmod);
        log_line("Overlay UI active (click pill to expand, Alt+Shift+S to hide/show).");
    }

    unsafe {
        let h_upd = CreateThread(
            core::ptr::null_mut(),
            0,
            update_check_thread,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        );
        if !h_upd.is_null() {
            CloseHandle(h_upd);
        }
    }

    let Some((mod_label, base, text_rva, text_len, resolved)) = (unsafe { locate_audio_module() }) else {
        log_line("ERROR: timed out waiting for discord_media_core.dll (and audio hooks not found in host module)");
        return 1;
    };

    CAPTURE_SR_OFF.store(resolved.capture_sr_off, Ordering::Release);
    CAPTURE_CH_OFF.store(resolved.capture_ch_off, Ordering::Release);
    log_line(&format!(
        "Audio engine in {mod_label} base={base:?} .text rva={text_rva:#x} len={text_len:#x} | capture_fmt=+{:#x}/+{:#x}",
        resolved.capture_sr_off, resolved.capture_ch_off
    ));

    let mut installed = Vec::new();
    let specs: &[(&str, Option<usize>, usize, &AtomicUsize)] = &[
        (
            "opus_encoder_ctl",
            resolved.opus_encoder_ctl,
            detour_opus_encoder_ctl as *const () as usize,
            &ORIG_OPUS_ENCODER_CTL,
        ),
        (
            "opus_encode_float",
            resolved.opus_encode_float,
            detour_opus_encode_float as *const () as usize,
            &ORIG_OPUS_ENCODE_FLOAT,
        ),
        (
            "opus_encoder_create",
            resolved.opus_encoder_create,
            detour_opus_encoder_create as *const () as usize,
            &ORIG_OPUS_ENCODER_CREATE,
        ),
        (
            "OpusEncoder::new",
            resolved.opus_encoder_new,
            detour_opus_encoder_new as *const () as usize,
            &ORIG_OPUS_ENCODER_NEW,
        ),
        (
            "Conn::set_codecs",
            resolved.conn_set_codecs,
            detour_conn_set_codecs as *const () as usize,
            &ORIG_CONN_SET_CODECS,
        ),
        (
            "VoiceProcessingStage::configure",
            resolved.voice_proc_configure,
            detour_voice_processing_configure as *const () as usize,
            &ORIG_VOICE_PROC_CONFIGURE,
        ),
        (
            "AudioProcessing::process_capture",
            resolved.apm_process_capture,
            detour_apm_process_capture as *const () as usize,
            &ORIG_APM_PROCESS_CAPTURE,
        ),
        (
            "AudioDeviceManager::open_device",
            resolved.audio_dev_open,
            detour_audio_dev_open as *const () as usize,
            &ORIG_AUDIO_DEV_OPEN,
        ),
        (
            "AudioDeviceManager::reopen_device",
            resolved.audio_dev_reopen,
            detour_audio_dev_reopen as *const () as usize,
            &ORIG_AUDIO_DEV_REOPEN,
        ),
    ];

    for (name, rva_opt, detour_addr, orig_slot) in specs {
        let Some(rva) = *rva_opt else {
            log_line(&format!("ERROR: failed to resolve {name} in {mod_label}"));
            continue;
        };
        let target = unsafe { base.add(rva) as *mut u8 };
        let prologue = unsafe { core::slice::from_raw_parts(target, 32) };
        let Some(stolen_len) = calc_stolen_len(prologue) else {
            log_line(&format!(
                "ERROR: unsupported prologue for {name} @ rva={rva:#x}"
            ));
            continue;
        };
        match unsafe { InlineHook::install(target, *detour_addr, stolen_len, orig_slot) } {
            Ok(hook) => {
                log_line(&format!(
                    "Hooked {name:32} @ {target:?} (rva={rva:#x}, stolen={stolen_len}B)"
                ));
                installed.push(hook);
            }
            Err(e) => {
                log_line(&format!("ERROR: failed to hook {name}: {e}"));
            }
        }
    }

    let count = installed.len();
    let _ = INSTALLED_HOOKS.set(Mutex::new(installed));

    log_line(&format!(
        "Ready: {count}/{} hooks active in {mod_label}. Join or rejoin a voice channel to activate stereo.",
        specs.len()
    ));
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst_dll: HMODULE,
    fdw_reason: DWORD,
    _lpv_reserved: *mut c_void,
) -> BOOL {
    match fdw_reason {
        DLL_PROCESS_ATTACH => {
            DLL_HANDLE.store(hinst_dll as usize, Ordering::Release);
            unsafe {
                DisableThreadLibraryCalls(hinst_dll);
                let h = CreateThread(
                    core::ptr::null_mut(),
                    0,
                    init_thread,
                    core::ptr::null_mut(),
                    0,
                    core::ptr::null_mut(),
                );
                if !h.is_null() {
                    CloseHandle(h);
                }
            }
        }
        DLL_PROCESS_DETACH => {
            ui::stop_ui_thread();
            if let Some(lock) = INSTALLED_HOOKS.get() {
                if let Ok(hooks) = lock.lock() {
                    for h in hooks.iter().rev() {
                        unsafe { h.restore() };
                    }
                }
            }
        }
        _ => {}
    }
    TRUE
}
