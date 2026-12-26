//! Discord Phoenix Stereo Audio Hook DLL (`phoenix_stereo_hook.dll`).
//!
//! Hooks seventeen verified entry points inside `discord_media_core.dll` (Official Discord Phoenix 2.0)
//! or nine inside `Discord.exe` / `discord_media.exe` (Legacy Beta / out-of-process mode) and hosts
//! an optional native Tokyo Night docked overlay UI owned by Discord Phoenix's main window:
//!   1. `AudioDeviceManager::open_device`   -> forces `capture_format.channels` (+0x73c / +0x824) 1 -> 2
//!   2. `AudioDeviceManager::reopen_device` -> forces `capture_format.channels` (+0x73c / +0x824) 1 -> 2
//!   3. `Conn::set_codecs`                  -> forces `selection.stereo_send = true` (+0x58)
//!   4. `OpusEncoder::new`                  -> guarantees stereo (2ch + OPUS_APPLICATION_AUDIO)
//!   5. `opus_encoder_create`               -> applies bitrate/CBR/CELT/Music/Fullband/DTX/C10/24-bit
//!   6. `opus_encoder_ctl`                  -> prevents runtime downgrades of stereo/bitrate/mode ctls
//!   7. `VoiceProcessingStage::configure`   -> forces `multi_channel_capture = true` (+0x67b)
//!   8. `AudioProcessing::process_capture`  -> preserves L/R separation if APM/Krisp collapses stereo
//!   9. `opus_encode_float`                 -> live mid-call CTL re-apply, DSP chain & L/R telemetry
//!  10. `TapProducer::push` (Phoenix 2.0)   -> downmixes 2ch -> 1ch only for remaining mono taps
//!  11-17. Self-Mic Test & Voice Messages   -> true 48 kHz 2ch stereo loopback + stereo Ogg/Opus voice messages

mod dsp;
mod trampoline;
mod ui;
mod wasapi;
mod win32;

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use phoenix_stereo_shared::{
    calc_stolen_len, opus, parse_pe64_pdata, parse_pe64_text, resolve_stereo_hooks_with_pdata,
    updater::{self, AnnouncementInfo, UpdateCheckResult, UpdateImportance, UpdateInfo},
    ResolvedStereo, StereoConfig,
};
use trampoline::InlineHook;
use win32::*;

// ---------------------------------------------------------------------------
// Lock-free hot audio config (zero Mutex locks on real-time audio threads)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct HotConfig {
    enabled: bool,
    cbr: bool,
    force_celt: bool,
    music_signal: bool,
    fullband: bool,
    disable_dtx: bool,
    apm_stereo_guard: bool,
    verbose_stats: bool,
    mic_test_stereo: bool,
    voice_msg_stereo: bool,
    complexity: u8,
    lsb_depth: u8,
    voice_msg_bitrate_kbps: u16,
    /// `0` = Auto (follow Discord voice channel bitrate slider), or `64..=510`.
    bitrate_kbps: u16,
}

impl HotConfig {
    fn pack(cfg: &StereoConfig) -> u64 {
        let mut bits = 0u64;
        if cfg.enabled { bits |= 1 << 0; }
        if cfg.cbr { bits |= 1 << 1; }
        if cfg.force_celt { bits |= 1 << 2; }
        if cfg.music_signal { bits |= 1 << 3; }
        if cfg.fullband { bits |= 1 << 4; }
        if cfg.disable_dtx { bits |= 1 << 5; }
        if cfg.apm_stereo_guard { bits |= 1 << 6; }
        if cfg.verbose_stats { bits |= 1 << 7; }
        if cfg.mic_test_stereo { bits |= 1 << 24; }
        if cfg.voice_msg_stereo { bits |= 1 << 25; }
        bits |= ((cfg.complexity.min(10) as u64) & 0xFF) << 8;
        bits |= ((cfg.lsb_depth.clamp(8, 24) as u64) & 0xFF) << 16;
        bits |= ((cfg.voice_msg_bitrate_kbps.clamp(64, 510) as u64) & 0x3FF) << 26;
        let mic_kbps = if cfg.bitrate_kbps == 0 {
            0u64
        } else {
            cfg.bitrate_kbps.clamp(64, 510) as u64
        };
        bits |= (mic_kbps & 0x3FF) << 36;
        bits
    }

    #[inline]
    fn load() -> Self {
        let bits = HOT_CFG.load(Ordering::Relaxed);
        let locked = CRITICAL_UPDATE_LOCK.load(Ordering::Relaxed);
        let raw_vm_kbps = ((bits >> 26) & 0x3FF) as u16;
        let raw_mic_kbps = ((bits >> 36) & 0x3FF) as u16;
        Self {
            enabled: ((bits & (1 << 0)) != 0) && !locked,
            cbr: (bits & (1 << 1)) != 0,
            force_celt: (bits & (1 << 2)) != 0,
            music_signal: (bits & (1 << 3)) != 0,
            fullband: (bits & (1 << 4)) != 0,
            disable_dtx: (bits & (1 << 5)) != 0,
            apm_stereo_guard: (bits & (1 << 6)) != 0,
            verbose_stats: (bits & (1 << 7)) != 0,
            mic_test_stereo: ((bits & (1 << 24)) != 0) && !locked,
            voice_msg_stereo: ((bits & (1 << 25)) != 0) && !locked,
            complexity: ((bits >> 8) & 0xFF) as u8,
            lsb_depth: ((bits >> 16) & 0xFF) as u8,
            voice_msg_bitrate_kbps: if raw_vm_kbps >= 64 { raw_vm_kbps } else { 128 },
            bitrate_kbps: if raw_mic_kbps == 0 {
                0
            } else {
                raw_mic_kbps.clamp(64, 510)
            },
        }
    }

    #[inline]
    fn want_stereo_capture(self) -> bool {
        self.enabled || self.mic_test_stereo || self.voice_msg_stereo
    }

    #[inline]
    fn voice_msg_bitrate_bps(self) -> usize {
        (self.voice_msg_bitrate_kbps.clamp(64, 510) as usize) * 1000
    }

    #[inline]
    fn effective_mic_bitrate_bps(self) -> usize {
        if !self.enabled || self.bitrate_kbps == 0 {
            LAST_DISCORD_BITRATE_BPS
                .load(Ordering::Acquire)
                .clamp(6_000, 512_000)
        } else {
            (self.bitrate_kbps.clamp(64, 510) as usize) * 1000
        }
    }
}

// ---------------------------------------------------------------------------
// Global hook state & live telemetry atomics
// ---------------------------------------------------------------------------

static DLL_HANDLE: AtomicUsize = AtomicUsize::new(0);
static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static WAITING_FOR_MEDIA: AtomicBool = AtomicBool::new(false);
static HOOK_CONFLICT: AtomicBool = AtomicBool::new(false);
static CRITICAL_UPDATE_LOCK: AtomicBool = AtomicBool::new(false);
static HOOKS_ACTIVE_COUNT: AtomicU32 = AtomicU32::new(0);
static HOOKS_TOTAL_COUNT: AtomicU32 = AtomicU32::new(ResolvedStereo::TOTAL_HOOKS as u32);
static ENCODER_EPOCH: AtomicU64 = AtomicU64::new(0);

static ORIG_CONN_SET_CODECS: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODER_NEW: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODER_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODER_CTL: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPUS_ENCODE_FLOAT: AtomicUsize = AtomicUsize::new(0);
static ORIG_VOICE_PROC_CONFIGURE: AtomicUsize = AtomicUsize::new(0);
static ORIG_APM_PROCESS_CAPTURE: AtomicUsize = AtomicUsize::new(0);
static ORIG_AUDIO_DEV_OPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_AUDIO_DEV_REOPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_TAP_PRODUCER_PUSH: AtomicUsize = AtomicUsize::new(0);
static ORIG_RAW_OPUS_ENCODER_NEW: AtomicUsize = AtomicUsize::new(0);
static ORIG_RAW_OPUS_ENCODE_FLOAT: AtomicUsize = AtomicUsize::new(0);
static ORIG_OGG_OPUS_WRITER_NEW: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_TAP: AtomicUsize = AtomicUsize::new(0);
static ORIG_TAP_CONSUMER_READ: AtomicUsize = AtomicUsize::new(0);
static ORIG_MIX_INTO_OUTPUT: AtomicUsize = AtomicUsize::new(0);
static ORIG_MIX_MONO_CONST_GAIN: AtomicUsize = AtomicUsize::new(0);

// Auto-extracted `AudioDeviceManager` capture_format offsets (0x738/0x820 on 2.0, 0x748 on Beta)
static CAPTURE_SR_OFF: AtomicUsize = AtomicUsize::new(0x748);
static CAPTURE_CH_OFF: AtomicUsize = AtomicUsize::new(0x74c);
// Auto-extracted tap, OggOpus, CodecSelection & opus::Encoder struct offsets
static TAP_CH_OFF: AtomicUsize = AtomicUsize::new(0x20);
static TAP_CONSUMER_CH_OFF: AtomicUsize = AtomicUsize::new(0x2c);
static OGG_HEADER_CH_OFF: AtomicUsize = AtomicUsize::new(0x36);
static SELECTION_STEREO_OFF: AtomicUsize = AtomicUsize::new(0x58);
static RAW_OPUS_ST_OFF: AtomicUsize = AtomicUsize::new(0x28);
static RAW_OPUS_CH_OFF: AtomicUsize = AtomicUsize::new(0x32);

static APM_FRAME_COUNTER: AtomicU64 = AtomicU64::new(0);
static APM_RESTORED_COUNT: AtomicU64 = AtomicU64::new(0);
static OPUS_FRAME_COUNTER: AtomicU64 = AtomicU64::new(0);
static TAP_DOWNMIX_COUNT: AtomicU64 = AtomicU64::new(0);
static STEREO_MIC_TEST_FRAMES: AtomicU64 = AtomicU64::new(0);
static STEREO_VOICEMSG_FRAMES: AtomicU64 = AtomicU64::new(0);
// Incremented by `Conn::set_codecs` when configuring a mic connection (first force `0 -> 1`
// or re-negotiation on a known mic `Conn*`) and decremented by `OpusEncoder::new`, so mic
// encoders are never mistaken for native Go Live / Screenshare stereo encoders.
static PENDING_FORCED_MIC_ENCODER: AtomicU32 = AtomicU32::new(0);

// Lock-free table of `Conn*` pointers seen with mono `stereo_send == 0` (mic connections).
const MAX_MIC_CONNS: usize = 16;
static MIC_CONNS: [AtomicUsize; MAX_MIC_CONNS] = [const { AtomicUsize::new(0) }; MAX_MIC_CONNS];
static MIC_CONN_NEXT: AtomicUsize = AtomicUsize::new(0);

fn track_mic_conn(conn: *mut u8) {
    let addr = conn as usize;
    if addr == 0 {
        return;
    }
    for slot in &MIC_CONNS {
        if slot.load(Ordering::Relaxed) == addr {
            return;
        }
    }
    let idx = MIC_CONN_NEXT.fetch_add(1, Ordering::Relaxed) % MAX_MIC_CONNS;
    MIC_CONNS[idx].store(addr, Ordering::Release);
}

fn is_known_mic_conn(conn: *mut u8) -> bool {
    let addr = conn as usize;
    if addr == 0 {
        return false;
    }
    MIC_CONNS.iter().any(|slot| slot.load(Ordering::Acquire) == addr)
}

// Config generation counter for lock-free live mid-call Opus CTL updates on the audio thread
static CONFIG_GEN: AtomicU64 = AtomicU64::new(1);
// Default packed bits: all audio toggles on, mic_test_stereo=1, voice_msg_stereo=1@128k, bitrate=320k, complexity=8, lsb_depth=24
static HOT_CFG: AtomicU64 = AtomicU64::new(
    0x7F | (8u64 << 8) | (24u64 << 16) | (1u64 << 24) | (1u64 << 25) | (128u64 << 26) | (320u64 << 36),
);
static LAST_DISCORD_BITRATE_BPS: AtomicUsize = AtomicUsize::new(64_000);
static LOGGED_FIRST_FRAME_ENC: AtomicUsize = AtomicUsize::new(0);
static ENCODE_ERR_LOGGED: AtomicU32 = AtomicU32::new(0);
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

// Live telemetry read by the overlay UI timer (lock-free)
static LAST_ENCODE_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_CLIP_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_PEAK_L: AtomicU32 = AtomicU32::new(0);
static LAST_PEAK_R: AtomicU32 = AtomicU32::new(0);
static LAST_CORRELATION: AtomicU32 = AtomicU32::new(0);
static LAST_BITRATE_KBPS: AtomicU32 = AtomicU32::new(0);
static LAST_GATE_CLOSED: AtomicBool = AtomicBool::new(false);
static LAST_CAPTURE_CH: AtomicU32 = AtomicU32::new(0);
static LAST_FRAME_BYTES: AtomicU32 = AtomicU32::new(0);
static LAST_TOC: AtomicU32 = AtomicU32::new(0);
static LAST_TRUE_STEREO: AtomicBool = AtomicBool::new(true);

static INSTALLED_HOOKS: OnceLock<Mutex<Vec<InlineHook>>> = OnceLock::new();
static DLL_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());
static CONFIG_CACHE: OnceLock<Mutex<StereoConfig>> = OnceLock::new();
static LAST_INI_MTIME: Mutex<Option<SystemTime>> = Mutex::new(None);
static UPDATE_INFO: OnceLock<Mutex<Option<UpdateInfo>>> = OnceLock::new();
static UPDATE_READY: AtomicBool = AtomicBool::new(false);
static UPDATE_CHECKING: AtomicBool = AtomicBool::new(false);
static UPDATE_DOWNLOADING: AtomicBool = AtomicBool::new(false);
static UPDATE_STATUS_MSG: OnceLock<Mutex<String>> = OnceLock::new();
static UPDATE_STAGED_READY: AtomicBool = AtomicBool::new(false);
static UPDATE_INSTALLED: AtomicBool = AtomicBool::new(false);
static UPDATE_FAILED: AtomicBool = AtomicBool::new(false);

const ANNOUNCEMENT_EDITION: &str = "standard";
static ANNOUNCEMENT_INFO: OnceLock<Mutex<Option<AnnouncementInfo>>> = OnceLock::new();
static ANNOUNCEMENT_GEN: AtomicU64 = AtomicU64::new(0);
static ANNOUNCEMENT_POLLER_STARTED: AtomicBool = AtomicBool::new(false);

// Lock-free tracker of stereo (2-channel) OpusEncoder* pointers + per-encoder applied config
// generation so ctl overrides never touch unrelated 1-channel encoders and multiple concurrent
// encoders each receive live mid-call config updates independently.
const MAX_TRACKED_ENCODERS: usize = 64;
static STEREO_ENCODERS: [AtomicUsize; MAX_TRACKED_ENCODERS] =
    [const { AtomicUsize::new(0) }; MAX_TRACKED_ENCODERS];
static STEREO_ENCODER_GENS: [AtomicU64; MAX_TRACKED_ENCODERS] =
    [const { AtomicU64::new(0) }; MAX_TRACKED_ENCODERS];
static STEREO_ENCODER_NEXT: AtomicUsize = AtomicUsize::new(0);

fn track_stereo_encoder(st: *mut c_void, applied_gen: u64) {
    let addr = st as usize;
    if addr == 0 {
        return;
    }
    for (idx, slot) in STEREO_ENCODERS.iter().enumerate() {
        if slot.load(Ordering::Relaxed) == addr {
            STEREO_ENCODER_GENS[idx].store(applied_gen, Ordering::Release);
            return;
        }
    }
    let idx = STEREO_ENCODER_NEXT.fetch_add(1, Ordering::Relaxed) % MAX_TRACKED_ENCODERS;
    STEREO_ENCODER_GENS[idx].store(applied_gen, Ordering::Release);
    STEREO_ENCODERS[idx].store(addr, Ordering::Release);
}

fn find_tracked_stereo_encoder(st: *mut c_void) -> Option<usize> {
    let addr = st as usize;
    if addr == 0 {
        return None;
    }
    STEREO_ENCODERS
        .iter()
        .position(|slot| slot.load(Ordering::Acquire) == addr)
}

fn is_tracked_stereo_encoder(st: *mut c_void) -> bool {
    find_tracked_stereo_encoder(st).is_some()
}

const MAX_VOICEMSG_ENCODERS: usize = 32;
static VOICEMSG_ENCODERS: [AtomicUsize; MAX_VOICEMSG_ENCODERS] =
    [const { AtomicUsize::new(0) }; MAX_VOICEMSG_ENCODERS];
static VOICEMSG_ENCODER_NEXT: AtomicUsize = AtomicUsize::new(0);
static ZERO_STEREO_1920: [f32; 1920] = [0.0f32; 1920];

fn track_voicemsg_encoder(st: *mut c_void) {
    let addr = st as usize;
    if addr == 0 {
        return;
    }
    for slot in &VOICEMSG_ENCODERS {
        if slot.load(Ordering::Relaxed) == addr {
            return;
        }
    }
    let idx = VOICEMSG_ENCODER_NEXT.fetch_add(1, Ordering::Relaxed) % MAX_VOICEMSG_ENCODERS;
    VOICEMSG_ENCODERS[idx].store(addr, Ordering::Release);
}

fn is_voicemsg_encoder(st: *mut c_void) -> bool {
    let addr = st as usize;
    if addr == 0 {
        return false;
    }
    VOICEMSG_ENCODERS
        .iter()
        .any(|slot| slot.load(Ordering::Acquire) == addr)
}

struct TlsStereoScratch {
    call_dsp: dsp::DspState,
    call_last_gain: f32,
    lb_ready: bool,
    lb_src: usize,
    lb_len: usize,
    lb_buf: [f32; 1920],
    lb_dsp_out: [f32; 1920],
    lb_dsp: dsp::DspState,
    lb_last_gain: f32,
    vm_ready: bool,
    vm_buf: [f32; 1920],
    vm_dsp_out: [f32; 1920],
    vm_dsp: dsp::DspState,
    vm_last_gain: f32,
}

impl TlsStereoScratch {
    fn new() -> Self {
        Self {
            call_dsp: dsp::DspState::new(),
            call_last_gain: 1.0,
            lb_ready: false,
            lb_src: 0,
            lb_len: 0,
            lb_buf: [0.0f32; 1920],
            lb_dsp_out: [0.0f32; 1920],
            lb_dsp: dsp::DspState::new(),
            lb_last_gain: 1.0,
            vm_ready: false,
            vm_buf: [0.0f32; 1920],
            vm_dsp_out: [0.0f32; 1920],
            vm_dsp: dsp::DspState::new(),
            vm_last_gain: 1.0,
        }
    }
}

thread_local! {
    static IN_NATIVE_STEREO_ENCODER_NEW: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static IN_VOICE_OPUS_ENCODER_NEW: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static IN_VOICEMSG_ENCODER_NEW: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static TLS_STEREO_SCRATCH: core::cell::RefCell<Box<TlsStereoScratch>> =
        core::cell::RefCell::new(Box::new(TlsStereoScratch::new()));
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

const MAX_LOG_BYTES: u64 = 512 * 1024;

fn rotate_log_if_large() {
    let _guard = LOG_LOCK.lock();
    let Some(dir) = DLL_DIR.get() else { return };
    let path = dir.join("phoenix_stereo.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = std::fs::write(&path, b"");
        }
    }
}

pub(crate) fn log_line(msg: &str) {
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

fn publish_hot_config(cfg: &StereoConfig) {
    HOT_CFG.store(HotConfig::pack(cfg), Ordering::Release);
    GAIN_MULT_BITS.store(db_to_linear(cfg.gain_db).to_bits(), Ordering::Release);
    dsp::HotDspConfig::store_from(cfg);
    dsp::HotLoudMicConfig::store_from(cfg);
    dsp::HotPluginsConfig::store_from(cfg);
}

/// Reloads `phoenix_stereo.ini` only when its modification timestamp has changed on disk
/// (avoids redundant disk I/O during rapid voice-connect hook sequences while still
/// honoring live edits from external CLI runs).
fn reload_config(force: bool) -> StereoConfig {
    if let Some(dir) = DLL_DIR.get() {
        let path = dir.join("phoenix_stereo.ini");
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let should_read = force || {
            let guard = LAST_INI_MTIME.lock().ok();
            match guard {
                Some(g) => *g != mtime,
                None => true,
            }
        };

        if !should_read {
            return get_config();
        }

        let cfg = std::fs::read_to_string(&path)
            .map(|t| StereoConfig::from_ini(&t))
            .unwrap_or_default();
        if let Ok(mut g) = LAST_INI_MTIME.lock() {
            *g = mtime;
        }
        publish_hot_config(&cfg);
        let lock = CONFIG_CACHE.get_or_init(|| Mutex::new(cfg.clone()));
        if let Ok(mut guard) = lock.lock() {
            if *guard != cfg {
                *guard = cfg.clone();
                CONFIG_GEN.fetch_add(1, Ordering::Release);
            }
        }
        return cfg;
    }

    let cfg = StereoConfig::default();
    publish_hot_config(&cfg);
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

/// Lock-free live DSP preview while dragging Gain / Width / Balance / EQ / LoudMic sliders (zero disk I/O).
pub(crate) fn apply_dsp_live(cfg: &StereoConfig) {
    dsp::HotDspConfig::store_from(cfg);
    dsp::HotLoudMicConfig::store_from(cfg);
    dsp::HotPluginsConfig::store_from(cfg);
    GAIN_MULT_BITS.store(db_to_linear(cfg.gain_db).to_bits(), Ordering::Release);
    if let Some(lock) = CONFIG_CACHE.get() {
        if let Ok(mut guard) = lock.lock() {
            *guard = cfg.clone();
        }
    }
}

pub(crate) fn update_config(cfg: StereoConfig) {
    let mut changed_ctl = false;
    let mut changed_gain = false;
    let lock = CONFIG_CACHE.get_or_init(|| Mutex::new(cfg.clone()));
    if let Ok(mut guard) = lock.lock() {
        changed_ctl = guard.enabled != cfg.enabled
            || guard.bitrate_kbps != cfg.bitrate_kbps
            || guard.cbr != cfg.cbr
            || guard.force_celt != cfg.force_celt
            || guard.music_signal != cfg.music_signal
            || guard.fullband != cfg.fullband
            || guard.disable_dtx != cfg.disable_dtx
            || guard.complexity != cfg.complexity
            || guard.lsb_depth != cfg.lsb_depth
            || guard.apm_stereo_guard != cfg.apm_stereo_guard
            || guard.mic_test_stereo != cfg.mic_test_stereo
            || guard.voice_msg_stereo != cfg.voice_msg_stereo
            || guard.voice_msg_bitrate_kbps != cfg.voice_msg_bitrate_kbps;
        changed_gain = guard.gain_db != cfg.gain_db;
        *guard = cfg.clone();
    }

    publish_hot_config(&cfg);

    if let Some(dir) = DLL_DIR.get() {
        let path = dir.join("phoenix_stereo.ini");
        if std::fs::write(&path, cfg.to_ini()).is_ok() {
            if let Ok(meta) = std::fs::metadata(&path) {
                if let Ok(mut g) = LAST_INI_MTIME.lock() {
                    *g = meta.modified().ok();
                }
            }
        }
    }

    if changed_ctl {
        CONFIG_GEN.fetch_add(1, Ordering::Release);
    }
    if changed_ctl || changed_gain {
        let br_str = if cfg.bitrate_kbps == 0 {
            format!(
                "auto({}k)",
                LAST_DISCORD_BITRATE_BPS.load(Ordering::Relaxed) / 1000
            )
        } else {
            format!("{}k", cfg.bitrate_kbps)
        };
        log_line(&format!(
            "UI config updated: enabled={} bitrate={br_str} gain={:+}dB cbr={} celt={} music={} fullband={} dtx_off={} c={} lsb={} apm_guard={}",
            cfg.enabled,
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

fn set_update_status(msg: impl Into<String>) {
    let lock = UPDATE_STATUS_MSG.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut g) = lock.lock() {
        *g = msg.into();
    }
}

pub(crate) fn update_status_snapshot() -> (bool, bool, bool, bool, bool, String) {
    let checking = UPDATE_CHECKING.load(Ordering::Acquire);
    let downloading = UPDATE_DOWNLOADING.load(Ordering::Acquire);
    let staged = UPDATE_STAGED_READY.load(Ordering::Acquire);
    let installed = UPDATE_INSTALLED.load(Ordering::Acquire);
    let failed = UPDATE_FAILED.load(Ordering::Acquire);
    let msg = UPDATE_STATUS_MSG
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.clone()))
        .unwrap_or_default();
    (checking, downloading, staged, installed, failed, msg)
}

pub(crate) fn available_update() -> Option<UpdateInfo> {
    if UPDATE_READY.load(Ordering::Acquire) {
        UPDATE_INFO
            .get()
            .and_then(|m| m.lock().ok().and_then(|g| g.clone()))
    } else {
        None
    }
}

pub(crate) fn announcement_generation() -> u64 {
    ANNOUNCEMENT_GEN.load(Ordering::Acquire)
}

pub(crate) fn current_announcement() -> Option<AnnouncementInfo> {
    ANNOUNCEMENT_INFO
        .get()
        .and_then(|m| m.lock().ok().and_then(|g| g.clone()))
}

fn start_announcement_poller() {
    if ANNOUNCEMENT_POLLER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let h = CreateThread(
            core::ptr::null_mut(),
            0,
            announcement_poll_thread,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        );
        if !h.is_null() {
            CloseHandle(h);
        } else {
            ANNOUNCEMENT_POLLER_STARTED.store(false, Ordering::Release);
        }
    }
}

unsafe extern "system" fn announcement_poll_thread(_param: *mut c_void) -> DWORD {
    // Brief startup delay so audio hook installation stays top priority.
    unsafe { Sleep(1500) };
    let lock = ANNOUNCEMENT_INFO.get_or_init(|| Mutex::new(None));

    loop {
        if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
            break;
        }
        match updater::fetch_announcement(ANNOUNCEMENT_EDITION) {
            Ok(next) => {
                let mut changed = false;
                if let Ok(mut guard) = lock.lock() {
                    if *guard != next {
                        *guard = next.clone();
                        changed = true;
                    }
                }
                if changed {
                    ANNOUNCEMENT_GEN.fetch_add(1, Ordering::Release);
                    if let Some(ref ann) = next {
                        log_line(&format!(
                            "Remote announcement active: id={} display={} level={} text=\"{}\"",
                            ann.id,
                            ann.display.as_str(),
                            ann.level.as_str(),
                            ann.text
                        ));
                    } else {
                        log_line("Remote announcement cleared/disabled.");
                    }
                }
            }
            Err(e) => {
                log_line(&format!("Remote announcement poll skipped: {e}"));
            }
        }

        // Poll every 1 hour, waking every 1s to honor DLL shutdown cleanly.
        for _ in 0..updater::ANNOUNCEMENT_POLL_INTERVAL_SECS {
            if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
                return 0;
            }
            unsafe { Sleep(1000) };
        }
    }
    0
}

pub(crate) fn trigger_update_check_async() {
    if UPDATE_CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    set_update_status("Checking GitHub...");
    unsafe {
        let h = CreateThread(
            core::ptr::null_mut(),
            0,
            update_check_thread,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        );
        if !h.is_null() {
            CloseHandle(h);
        } else {
            UPDATE_CHECKING.store(false, Ordering::Release);
        }
    }
}

pub(crate) fn trigger_one_click_update() {
    if UPDATE_INSTALLED.load(Ordering::Acquire) {
        set_update_status("Already installed! Restart Discord to load the new version.");
        return;
    }
    let Some(info) = available_update() else {
        return;
    };
    let Some(dir) = DLL_DIR.get().cloned() else {
        UPDATE_FAILED.store(true, Ordering::Release);
        set_update_status("Install directory unknown");
        return;
    };

    if UPDATE_DOWNLOADING.swap(true, Ordering::AcqRel) {
        return;
    }
    UPDATE_FAILED.store(false, Ordering::Release);

    let latest_ver = info.latest_version.clone();
    let zip_url = info.zip_download_url.clone();
    let exe_url = info.exe_download_url.clone().unwrap_or_else(|| {
        format!(
            "https://github.com/{}/{}/releases/download/{}/phoenix-stereo.exe",
            updater::GITHUB_OWNER,
            updater::GITHUB_REPO,
            latest_ver
        )
    });
    let dll_url = info.dll_download_url.clone().unwrap_or_else(|| {
        format!(
            "https://github.com/{}/{}/releases/download/{}/phoenix_stereo_hook.dll",
            updater::GITHUB_OWNER,
            updater::GITHUB_REPO,
            latest_ver
        )
    });
    let already_staged = UPDATE_STAGED_READY.load(Ordering::Acquire)
        && updater::staged_update_version(&dir).as_deref() == Some(latest_ver.as_str());

    if already_staged {
        set_update_status(format!("Installing {latest_ver}..."));
    } else {
        set_update_status(format!("Downloading {latest_ver}..."));
    }

    std::thread::spawn(move || {
        log_line(&format!(
            "1-click update started: target={latest_ver} dir={} zip={:?} exe={exe_url}",
            dir.display(),
            zip_url
        ));

        let stage_res = if already_staged {
            Ok(dir.join("pending_update"))
        } else if let Some(ref zurl) = zip_url {
            match updater::download_and_stage_update(zurl, &latest_ver, &dir) {
                Ok(p) => Ok(p),
                Err(zip_err) => {
                    log_line(&format!(
                        "ZIP update download failed ({zip_err}); falling back to direct release binaries..."
                    ));
                    updater::download_and_stage_direct_update(&exe_url, &dll_url, &latest_ver, &dir)
                }
            }
        } else {
            updater::download_and_stage_direct_update(&exe_url, &dll_url, &latest_ver, &dir)
        };

        match stage_res {
            Ok(_) => {
                UPDATE_STAGED_READY.store(true, Ordering::Release);
                set_update_status(format!("Installing {latest_ver}..."));
                log_line(&format!("Staged {latest_ver} into pending_update/"));

                match updater::apply_staged_update(&dir, true) {
                    Ok(report) => {
                        UPDATE_STAGED_READY.store(false, Ordering::Release);
                        UPDATE_INSTALLED.store(true, Ordering::Release);
                        UPDATE_FAILED.store(false, Ordering::Release);
                        set_update_status(format!(
                            "Installed {latest_ver}! Restart Discord to finish."
                        ));
                        log_line(&format!(
                            "1-click update to {} verified on disk (dll={}B, exe={}B, watcher_restarted={}).",
                            report.version, report.dll_bytes, report.exe_bytes, report.watcher_restarted
                        ));
                    }
                    Err(e) => {
                        UPDATE_FAILED.store(true, Ordering::Release);
                        set_update_status(format!("Install failed: {e}"));
                        log_line(&format!("ERROR applying staged update {latest_ver}: {e}"));
                    }
                }
            }
            Err(e) => {
                UPDATE_FAILED.store(true, Ordering::Release);
                set_update_status(format!("Download failed: {e}"));
                log_line(&format!("1-click update download/stage failed: {e}"));
            }
        }
        UPDATE_DOWNLOADING.store(false, Ordering::Release);
    });
}

unsafe extern "system" fn update_check_thread(_param: *mut c_void) -> DWORD {
    if let Some(dir) = DLL_DIR.get() {
        if updater::staged_update_version(dir).is_some() {
            UPDATE_STAGED_READY.store(true, Ordering::Release);
        }
    }
    match updater::check_for_update() {
        UpdateCheckResult::UpdateAvailable(info) => {
            let note = info
                .message
                .as_deref()
                .map(|m| format!(" | note: {m}"))
                .unwrap_or_default();
            match info.importance {
                UpdateImportance::Hotfix => {
                    log_line(&format!(
                        "Update available [HOTFIX - silent in UI]: {} -> {} ({}){note}",
                        info.current_version, info.latest_version, info.release_url
                    ));
                    set_update_status(format!("Hotfix {} available", info.latest_version));
                }
                UpdateImportance::Critical => {
                    CRITICAL_UPDATE_LOCK.store(true, Ordering::Release);
                    CONFIG_GEN.fetch_add(1, Ordering::Release);
                    log_line(&format!(
                        "CRITICAL UPDATE REQUIRED: {} -> {} ({}){note} - stereo disabled until updated",
                        info.current_version, info.latest_version, info.release_url
                    ));
                    let lock = UPDATE_INFO.get_or_init(|| Mutex::new(None));
                    if let Ok(mut g) = lock.lock() {
                        *g = Some(info);
                    }
                    UPDATE_READY.store(true, Ordering::Release);
                    set_update_status("Critical update required");
                }
                UpdateImportance::Recommended => {
                    log_line(&format!(
                        "Update available [RECOMMENDED]: {} -> {} ({}){note}",
                        info.current_version, info.latest_version, info.release_url
                    ));
                    let lock = UPDATE_INFO.get_or_init(|| Mutex::new(None));
                    if let Ok(mut g) = lock.lock() {
                        *g = Some(info);
                    }
                    UPDATE_READY.store(true, Ordering::Release);
                    set_update_status("Update available");
                }
            }
        }
        UpdateCheckResult::UpToDate => {
            log_line(&format!(
                "Update check: up to date (v{})",
                updater::APP_VERSION
            ));
            set_update_status(format!("Up to date (v{})", updater::APP_VERSION));
        }
        UpdateCheckResult::NoReleaseYet => {
            log_line("Update check: no published GitHub release found yet.");
            set_update_status("No GitHub release yet");
        }
        UpdateCheckResult::Error(e) => {
            log_line(&format!("Update check skipped: {e}"));
            set_update_status(format!("Check failed: {e}"));
        }
    }
    UPDATE_CHECKING.store(false, Ordering::Release);
    0
}

pub(crate) fn read_telemetry() -> ui::TelemetrySnapshot {
    let now = unsafe { GetTickCount64() };
    let last_tick = LAST_ENCODE_TICK.load(Ordering::Acquire);
    let last_clip = LAST_CLIP_TICK.load(Ordering::Acquire);
    let active = last_tick != 0 && now.saturating_sub(last_tick) < 1200;
    let clipping = active && last_clip != 0 && now.saturating_sub(last_clip) < 400;
    ui::TelemetrySnapshot {
        active,
        clipping,
        gate_closed: active && LAST_GATE_CLOSED.load(Ordering::Relaxed),
        true_stereo: LAST_TRUE_STEREO.load(Ordering::Relaxed),
        capture_ch: LAST_CAPTURE_CH.load(Ordering::Relaxed),
        bitrate_kbps: if active {
            LAST_BITRATE_KBPS.load(Ordering::Relaxed)
        } else {
            0
        },
        toc: LAST_TOC.load(Ordering::Relaxed) as u8,
        peak_l: f32::from_bits(LAST_PEAK_L.load(Ordering::Relaxed)),
        peak_r: f32::from_bits(LAST_PEAK_R.load(Ordering::Relaxed)),
        correlation: if active {
            f32::from_bits(LAST_CORRELATION.load(Ordering::Relaxed))
        } else {
            0.0
        },
        apm_restored: APM_RESTORED_COUNT.load(Ordering::Relaxed),
        hooks_active: HOOKS_ACTIVE_COUNT.load(Ordering::Relaxed),
        hooks_total: HOOKS_TOTAL_COUNT.load(Ordering::Relaxed),
        waiting_media: WAITING_FOR_MEDIA.load(Ordering::Relaxed),
        hook_conflict: HOOK_CONFLICT.load(Ordering::Relaxed),
        encoder_epoch: ENCODER_EPOCH.load(Ordering::Acquire),
        discord_bitrate_kbps: (LAST_DISCORD_BITRATE_BPS.load(Ordering::Relaxed) / 1000) as u32,
        wasapi: wasapi::snapshot(),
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
type FnTapProducerPush =
    unsafe extern "C" fn(tap: *mut u8, samples: *const f32, samples_len: usize, ts: u64);
type FnRawOpusEncoderNew =
    unsafe extern "C" fn(out: *mut u8, sr_enum: u8, ch_enum: u8, app_enum: u8) -> *mut u8;
type FnRawOpusEncodeFloat = unsafe extern "C" fn(
    out: *mut u8,
    enc: *mut u8,
    pcm_ptr: *const f32,
    pcm_len: usize,
    out_buf: *mut u8,
    out_cap: usize,
) -> *mut u8;
type FnOggOpusWriterNew =
    unsafe extern "C" fn(out: *mut u8, writer: *mut u8, serial: u32, header_cfg: *mut u8) -> *mut u8;
type FnCreateTap =
    unsafe extern "C" fn(out: *mut u8, point: u8, channels: u16, buffer_ms: u32) -> *mut u8;
type FnTapConsumerRead =
    unsafe extern "C" fn(consumer: *mut u8, dst: *mut f32, len: usize) -> bool;
type FnMixIntoOutput = unsafe extern "C" fn(
    mode: u8,
    out_buf: *mut f32,
    out_len: usize,
    src_buf: *const f32,
    src_len: usize,
    src_ch: usize,
    out_ch: usize,
    prev_gain: f32,
    target_gain: f32,
);
type FnMixMonoConstGain = unsafe extern "C" fn(
    mode: u8,
    out_buf: *mut f32,
    out_len: usize,
    src_buf: *const f32,
    src_len: usize,
    gain_pair: u64,
);

// ---------------------------------------------------------------------------
// Shared Opus CTL applier (used at encoder creation AND live mid-call)
// ---------------------------------------------------------------------------

unsafe fn apply_opus_ctls(ctl: FnOpusEncoderCtl, st: *mut c_void, cfg: &HotConfig) -> String {
    let force_ch = if cfg.enabled { 2 } else { opus::OPUS_AUTO };
    let r_ch = unsafe { ctl(st, opus::OPUS_SET_FORCE_CHANNELS, force_ch, 0) };

    let br = cfg.effective_mic_bitrate_bps();
    let r_br = unsafe { ctl(st, opus::OPUS_SET_BITRATE, br, 0) };

    let vbr = if cfg.enabled && cfg.cbr { 0 } else { 1 };
    let r_vbr = unsafe { ctl(st, opus::OPUS_SET_VBR, vbr, 0) };
    // Enforce Constrained VBR when VBR is active to stop wild bitrate swings and jitter spikes.
    let cvbr = if vbr == 1 { 1 } else { 0 };
    let r_cvbr = unsafe { ctl(st, opus::OPUS_SET_VBR_CONSTRAINT, cvbr, 0) };

    let mode = if cfg.enabled && cfg.force_celt {
        opus::MODE_CELT_ONLY
    } else {
        opus::OPUS_AUTO
    };
    let r_mode = unsafe { ctl(st, opus::OPUS_SET_FORCE_MODE, mode, 0) };

    let sig = if cfg.enabled && cfg.music_signal {
        opus::OPUS_SIGNAL_MUSIC
    } else {
        opus::OPUS_AUTO
    };
    let r_sig = unsafe { ctl(st, opus::OPUS_SET_SIGNAL, sig, 0) };

    let bw = if cfg.enabled && cfg.fullband {
        opus::OPUS_BANDWIDTH_FULLBAND
    } else {
        opus::OPUS_AUTO
    };
    let r_bw1 = unsafe { ctl(st, opus::OPUS_SET_MAX_BANDWIDTH, bw, 0) };
    let r_bw2 = unsafe { ctl(st, opus::OPUS_SET_BANDWIDTH, bw, 0) };

    let dtx = if cfg.enabled && cfg.disable_dtx { 0 } else { 1 };
    let r_dtx = unsafe { ctl(st, opus::OPUS_SET_DTX, dtx, 0) };

    let comp = cfg.complexity.min(10) as usize;
    let r_comp = unsafe { ctl(st, opus::OPUS_SET_COMPLEXITY, comp, 0) };
    let lsb = cfg.lsb_depth.clamp(8, 24) as usize;
    let r_lsb = unsafe { ctl(st, opus::OPUS_SET_LSB_DEPTH, lsb, 0) };

    let fec = if cfg.enabled && cfg.force_celt { 0 } else { 1 };
    let r_fec = unsafe { ctl(st, opus::OPUS_SET_INBAND_FEC, fec, 0) };

    format!(
        "force_ch={}({r_ch}) bitrate={br}{}({r_br}) cbr={}({r_vbr}) cvbr={cvbr}({r_cvbr}) celt={}({r_mode}) music={}({r_sig}) fullband={}({r_bw1},{r_bw2}) dtx={dtx}({r_dtx}) fec={fec}({r_fec}) comp={comp}({r_comp}) lsb={lsb}({r_lsb})",
        if cfg.enabled { "2" } else { "auto" },
        if cfg.enabled && cfg.bitrate_kbps == 0 { "[auto]" } else { "" },
        if vbr == 0 { 1 } else { 0 },
        if mode == opus::MODE_CELT_ONLY { 1 } else { 0 },
        if sig == opus::OPUS_SIGNAL_MUSIC { 1 } else { 0 },
        if bw == opus::OPUS_BANDWIDTH_FULLBAND { 1 } else { 0 },
    )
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
    let cfg = reload_config(false);
    ENCODER_EPOCH.fetch_add(1, Ordering::Release);
    if cfg.enabled && !CRITICAL_UPDATE_LOCK.load(Ordering::Relaxed) && !selection.is_null() {
        let stereo_off = SELECTION_STEREO_OFF.load(Ordering::Relaxed);
        let stereo_ptr = unsafe { selection.add(stereo_off) };
        let prev = unsafe { *stereo_ptr };
        if prev != 1 {
            unsafe { *stereo_ptr = 1 };
            track_mic_conn(conn);
            PENDING_FORCED_MIC_ENCODER.fetch_add(1, Ordering::AcqRel);
            let br_str = if cfg.bitrate_kbps == 0 {
                "auto".to_string()
            } else {
                format!("{}k", cfg.bitrate_kbps)
            };
            log_line(&format!(
                "Conn::set_codecs: forced stereo_send {prev} -> 1 (conn={conn:?}, +0x{stereo_off:x}, bitrate={br_str} cbr={} celt={})",
                cfg.cbr, cfg.force_celt
            ));
        } else if is_known_mic_conn(conn) {
            PENDING_FORCED_MIC_ENCODER.fetch_add(1, Ordering::AcqRel);
            log_line(&format!(
                "Conn::set_codecs: known mic conn={conn:?} re-negotiated with stereo_send=1"
            ));
        } else {
            log_line(&format!(
                "Conn::set_codecs: native stereo conn={conn:?} (stereo_send already 1)"
            ));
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
    let cfg = reload_config(false);
    let consumed_forced_mic = {
        let mut cur = PENDING_FORCED_MIC_ENCODER.load(Ordering::Acquire);
        loop {
            if cur == 0 {
                break false;
            }
            match PENDING_FORCED_MIC_ENCODER.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break true,
                Err(next) => cur = next,
            }
        }
    };
    let native_stereo = stereo_enum == 1 && !consumed_forced_mic;
    let effective = if cfg.enabled && !CRITICAL_UPDATE_LOCK.load(Ordering::Relaxed) {
        1
    } else {
        stereo_enum
    };
    log_line(&format!(
        "OpusEncoder::new: pt={pt} stereo_enum={stereo_enum} -> {effective} ({}{})",
        if effective == 1 { "2ch AUDIO" } else { "1ch VOIP" },
        if native_stereo { ", native stereo" } else { "" }
    ));
    IN_VOICE_OPUS_ENCODER_NEW.with(|c| c.set(true));
    IN_NATIVE_STEREO_ENCODER_NEW.with(|c| c.set(native_stereo));
    let orig: FnOpusEncoderNew =
        unsafe { core::mem::transmute(ORIG_OPUS_ENCODER_NEW.load(Ordering::Acquire)) };
    let ret = unsafe { orig(out, pt, effective, cfg_ptr) };
    IN_NATIVE_STEREO_ENCODER_NEW.with(|c| c.set(false));
    IN_VOICE_OPUS_ENCODER_NEW.with(|c| c.set(false));
    ret
}

unsafe extern "C" fn detour_opus_encoder_create(
    fs: i32,
    channels: i32,
    application: i32,
    error: *mut i32,
) -> *mut c_void {
    let _ = reload_config(false);
    let hot = HotConfig::load();
    let is_screenshare_native = IN_NATIVE_STEREO_ENCODER_NEW.with(|c| c.get());
    let is_voicemsg_new = IN_VOICEMSG_ENCODER_NEW.with(|c| c.get());
    let orig_create: FnOpusEncoderCreate =
        unsafe { core::mem::transmute(ORIG_OPUS_ENCODER_CREATE.load(Ordering::Acquire)) };
    let st = unsafe { orig_create(fs, channels, application, error) };

    if !st.is_null() {
        ENCODER_EPOCH.fetch_add(1, Ordering::Release);
    }

    if !st.is_null() && channels == 2 && fs == 48_000 {
        if is_voicemsg_new || is_screenshare_native {
            // Voice Message encoders are configured in `detour_raw_opus_encoder_new`;
            // native Go Live / Soundshare stereo encoders must not receive mic DSP.
        } else if hot.enabled {
            let cur_gen = CONFIG_GEN.load(Ordering::Acquire);
            track_stereo_encoder(st, cur_gen);
            let orig_ctl_addr = ORIG_OPUS_ENCODER_CTL.load(Ordering::Acquire);
            if orig_ctl_addr != 0 {
                let ctl: FnOpusEncoderCtl = unsafe { core::mem::transmute(orig_ctl_addr) };
                let applied = unsafe { apply_opus_ctls(ctl, st, &hot) };
                log_line(&format!(
                    "opus_encoder_create: st={st:?} fs={fs} ch={channels} app={application} -> {applied}"
                ));
            }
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

    let hot = HotConfig::load();
    if hot.voice_msg_stereo && is_voicemsg_encoder(st) {
        match request {
            opus::OPUS_SET_BITRATE => arg1 = hot.voice_msg_bitrate_bps(),
            opus::OPUS_SET_DTX => arg1 = 0,
            opus::OPUS_SET_FORCE_CHANNELS => arg1 = 2,
            opus::OPUS_SET_FORCE_MODE if hot.force_celt => arg1 = opus::MODE_CELT_ONLY,
            opus::OPUS_SET_SIGNAL if hot.music_signal => arg1 = opus::OPUS_SIGNAL_MUSIC,
            opus::OPUS_SET_MAX_BANDWIDTH | opus::OPUS_SET_BANDWIDTH => {
                arg1 = opus::OPUS_BANDWIDTH_FULLBAND;
            }
            opus::OPUS_SET_COMPLEXITY => arg1 = hot.complexity.min(10) as usize,
            opus::OPUS_SET_LSB_DEPTH => arg1 = hot.lsb_depth.clamp(8, 24) as usize,
            _ => {}
        }
        return unsafe { orig_ctl(st, request, arg1, arg2) };
    }

    if is_tracked_stereo_encoder(st) {
        if request == opus::OPUS_SET_BITRATE && (6_000..=512_000).contains(&arg1) {
            LAST_DISCORD_BITRATE_BPS.store(arg1, Ordering::Release);
        }
        if hot.enabled {
            match request {
                opus::OPUS_SET_BITRATE if hot.bitrate_kbps > 0 => {
                    let target = (hot.bitrate_kbps.clamp(64, 510) as usize) * 1000;
                    if arg1 != target {
                        log_line(&format!(
                            "opus_encoder_ctl: override OPUS_SET_BITRATE {arg1} -> {target}"
                        ));
                        arg1 = target;
                    }
                }
                opus::OPUS_SET_VBR if hot.cbr => {
                    arg1 = 0;
                }
                opus::OPUS_SET_VBR_CONSTRAINT => {
                    arg1 = if hot.cbr { 0 } else { 1 };
                }
                opus::OPUS_SET_DTX if hot.disable_dtx => {
                    arg1 = 0;
                }
                opus::OPUS_SET_FORCE_CHANNELS => {
                    arg1 = 2;
                }
                opus::OPUS_SET_FORCE_MODE if hot.force_celt => {
                    arg1 = opus::MODE_CELT_ONLY;
                }
                opus::OPUS_SET_SIGNAL if hot.music_signal => {
                    arg1 = opus::OPUS_SIGNAL_MUSIC;
                }
                opus::OPUS_SET_MAX_BANDWIDTH | opus::OPUS_SET_BANDWIDTH if hot.fullband => {
                    arg1 = opus::OPUS_BANDWIDTH_FULLBAND;
                }
                opus::OPUS_SET_COMPLEXITY => {
                    arg1 = hot.complexity.min(10) as usize;
                }
                opus::OPUS_SET_LSB_DEPTH => {
                    arg1 = hot.lsb_depth.clamp(8, 24) as usize;
                }
                opus::OPUS_SET_INBAND_FEC => {
                    arg1 = if hot.force_celt { 0 } else { 1 };
                }
                _ => {}
            }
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
    let _ = reload_config(false);
    let hot = HotConfig::load();
    if hot.want_stereo_capture() && !stage.is_null() {
        let prev_67b = unsafe { *stage.add(0x67b) };
        let prev_67e = unsafe { *stage.add(0x67e) };
        if capture_channels >= 2 {
            let mut changed = false;
            if prev_67b == 0 {
                unsafe { *stage.add(0x67b) = 1 };
                changed = true;
            }
            if prev_67e != 0 {
                unsafe { *stage.add(0x67e) = 0 };
                changed = true;
            }
            if changed {
                log_line(&format!(
                    "VoiceProcessingStage::configure: ch={capture_channels} sr_enum={sample_rate_enum} | forced multi_channel_capture=1 collapse_mono=0 (was {prev_67b}/{prev_67e})"
                ));
            }
        } else if prev_67b == 0 {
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
    let _ = reload_config(false);
    let hot = HotConfig::load();
    if !hot.want_stereo_capture() {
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

/// Downmixes 2-channel interleaved 10ms/20ms capture buffers (960 / 1920 floats) to 1-channel
/// mono (480 / 960 floats) whenever Discord pushes them into a 1-channel (`tap.channels == 1`)
/// `TapProducer` with `ts == 0` (such as Discord's Mic Test voice monitor and mono capture taps).
///
/// Without this, `AudioPipeline::set_voice_monitor` creates a hardcoded 1-channel ring buffer
/// whose mixer consumer always reads 480 mono floats per 10ms, so pushing 960 interleaved stereo
/// floats makes Mic Test play back at 0.5x speed (one octave lower / heavy deep voice).
unsafe extern "C" fn detour_tap_producer_push(
    tap: *mut u8,
    samples: *const f32,
    samples_len: usize,
    ts: u64,
) {
    let orig: FnTapProducerPush =
        unsafe { core::mem::transmute(ORIG_TAP_PRODUCER_PUSH.load(Ordering::Acquire)) };

    if ts == 0
        && !tap.is_null()
        && !samples.is_null()
        && (samples_len == 960 || samples_len == 1920)
    {
        let ch_off = TAP_CH_OFF.load(Ordering::Relaxed);
        let tap_ch = unsafe { *(tap.add(ch_off) as *const u16) };
        if tap_ch == 1 {
            let frames = samples_len / 2;
            let mut mono_buf = [0.0f32; 960];
            let src = unsafe { core::slice::from_raw_parts(samples, samples_len) };
            for i in 0..frames {
                mono_buf[i] = 0.5 * (src[i * 2] + src[i * 2 + 1]);
            }
            if TAP_DOWNMIX_COUNT.fetch_add(1, Ordering::Relaxed) == 0 {
                log_line(&format!(
                    "TapProducer::push: downmixing 2ch ({samples_len}) -> 1ch ({frames}) for mono voice_monitor/capture tap"
                ));
            }
            unsafe { orig(tap, mono_buf.as_ptr(), frames, ts) };
            return;
        }
    }

    unsafe { orig(tap, samples, samples_len, ts) };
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

    // 100% lock-free hot path on the real-time capture thread.
    let hot = HotConfig::load();
    if !hot.want_stereo_capture() || apm.is_null() || samples_ptr.is_null() {
        return unsafe { orig(out, apm, samples_ptr, samples_len, meta) };
    }

    let capture_ch = unsafe { *(apm.add(0x488) as *const usize) };
    // 10ms @ 48kHz stereo = 960 floats; 20ms @ 48kHz stereo = 1920 floats.
    // Checking `samples_len` guarantees stereo guard runs even on the very first call before
    // `apm+0x488` catches up from 1 to 2.
    let is_stereo_buf = samples_len == 960 || samples_len == 1920;
    let effective_ch = if is_stereo_buf { 2 } else { capture_ch as u32 };
    LAST_CAPTURE_CH.store(effective_ch, Ordering::Relaxed);

    let frame_idx = APM_FRAME_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut raw_stereo = [0.0f32; 1920];
    let raw_apm_bypass = dsp::HotLoudMicConfig::raw_apm_active() && is_stereo_buf;
    let guard_stereo = (hot.apm_stereo_guard || raw_apm_bypass) && is_stereo_buf;
    let mut in_metrics = (0.0f32, 0.0f32, 0.0f32);

    if guard_stereo {
        let slice = unsafe { core::slice::from_raw_parts(samples_ptr, samples_len) };
        raw_stereo[..samples_len].copy_from_slice(slice);
        in_metrics = stereo_metrics(&raw_stereo[..samples_len]);
    }

    let ret = unsafe { orig(out, apm, samples_ptr, samples_len, meta) };

    let mut out_metrics = (0.0f32, 0.0f32, 0.0f32);
    let mut restored = false;

    if guard_stereo {
        let out_slice = unsafe { core::slice::from_raw_parts_mut(samples_ptr, samples_len) };
        out_metrics = stereo_metrics(out_slice);
        // If LoudMic Raw Pre-APM Bypass is enabled (while audio is unmuted), restore raw capture
        // PCM directly so Discord's APM/AGC never ducks loudness; otherwise restore only when
        // APM/Krisp collapses real L/R stereo separation into dual-mono.
        let unmuted = out_metrics.0 > 1e-5 || out_metrics.1 > 1e-5;
        let stereo_collapsed =
            in_metrics.2 > 1e-5 && out_metrics.2 < in_metrics.2 * 0.05 && unmuted;
        if (raw_apm_bypass && unmuted) || stereo_collapsed {
            out_slice.copy_from_slice(&raw_stereo[..samples_len]);
            restored = true;
            APM_RESTORED_COUNT.fetch_add(1, Ordering::Relaxed);
        }
    }

    if (frame_idx == 0 && effective_ch != 2) || (hot.verbose_stats && frame_idx % 300 == 0) {
        let restored_total = APM_RESTORED_COUNT.load(Ordering::Relaxed);
        if effective_ch != 2 {
            log_line(&format!(
                "APM [frame={frame_idx}]: WARNING capture_ch={capture_ch} len={samples_len} (Windows capture device is MONO; set to 2-channel 48000 Hz in Windows Sound Settings)"
            ));
        } else {
            log_line(&format!(
                "APM [frame={frame_idx}]: ch=2 (apm_ch={capture_ch}) len={samples_len} | in(L={:.4} R={:.4} diff={:.4}) out(L={:.4} R={:.4} diff={:.4}) restored_now={restored} total_restored={restored_total}",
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

    let tracked_slot = find_tracked_stereo_encoder(st);
    let tracked = tracked_slot.is_some();
    let hot = HotConfig::load();

    // Apply live UI/config edits directly on the audio thread owning `st` (100% lock-free),
    // tracked per-encoder slot so concurrent encoders never miss an update.
    if let Some(slot_idx) = tracked_slot {
        let cfg_gen = CONFIG_GEN.load(Ordering::Acquire);
        if cfg_gen != STEREO_ENCODER_GENS[slot_idx].load(Ordering::Relaxed) {
            STEREO_ENCODER_GENS[slot_idx].store(cfg_gen, Ordering::Release);
            let orig_ctl_addr = ORIG_OPUS_ENCODER_CTL.load(Ordering::Acquire);
            if orig_ctl_addr != 0 {
                let ctl: FnOpusEncoderCtl = unsafe { core::mem::transmute(orig_ctl_addr) };
                let applied = unsafe { apply_opus_ctls(ctl, st, &hot) };
                log_line(&format!("Live Opus update (mid-call): {applied}"));
            }
        }
    }

    let mut metrics = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut frame_idx = 0u64;
    let mut boosted_buf = [0.0f32; 5760];
    let mut effective_pcm = pcm;
    let mut clipped_any = false;
    let mut gate_closed = false;

    if tracked && !pcm.is_null() && frame_size > 0 && frame_size <= 2880 {
        frame_idx = OPUS_FRAME_COUNTER.fetch_add(1, Ordering::Relaxed);
        let frames = frame_size as usize;
        let sample_count = frames * 2;
        let src = unsafe { core::slice::from_raw_parts(pcm, sample_count) };
        let target_gain = f32::from_bits(GAIN_MULT_BITS.load(Ordering::Relaxed));
        let dsp_cfg = dsp::HotDspConfig::load();

        let ran_dsp = TLS_STEREO_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let prev_gain = scratch.call_last_gain;
            let ramping = (target_gain - prev_gain).abs() > 1e-4;
            let run_dsp = hot.enabled
                && (dsp_cfg.is_active() || ramping || (target_gain - 1.0).abs() > 1e-4);
            if !run_dsp {
                return false;
            }
            let res = scratch.call_dsp.process_frame(
                src,
                &mut boosted_buf[..sample_count],
                frames,
                &dsp_cfg,
                prev_gain,
                target_gain,
            );
            clipped_any = res.clipped;
            gate_closed = res.gate_closed;
            if ramping {
                scratch.call_last_gain = target_gain;
            }
            true
        });

        let active_samples: &[f32] = if ran_dsp {
            effective_pcm = boosted_buf.as_ptr();
            &boosted_buf[..sample_count]
        } else {
            src
        };

        metrics = dsp::stereo_metrics_full(active_samples);
        LAST_PEAK_L.store(metrics.0.to_bits(), Ordering::Relaxed);
        LAST_PEAK_R.store(metrics.1.to_bits(), Ordering::Relaxed);
        LAST_GATE_CLOSED.store(gate_closed, Ordering::Relaxed);
        let peak_max = metrics.0.max(metrics.1);
        // Only update stereo/dual-mono & correlation when above noise floor so silence doesn't flicker UI.
        if peak_max > 2e-4 {
            let is_stereo = metrics.2 > 1e-4 || metrics.2 > peak_max * 0.02;
            LAST_TRUE_STEREO.store(is_stereo, Ordering::Relaxed);
            LAST_CORRELATION.store(metrics.3.to_bits(), Ordering::Relaxed);
        }
    }

    let nbytes = unsafe { orig(st, effective_pcm, frame_size, data, max_data_bytes) };

    if tracked {
        let st_addr = st as usize;
        if LOGGED_FIRST_FRAME_ENC.swap(st_addr, Ordering::AcqRel) != st_addr {
            log_line(&format!(
                "opus_encode_float [first]: st={st:?} frame={frame_size} max_data_bytes={max_data_bytes} bytes={nbytes} target_br={}k",
                hot.effective_mic_bitrate_bps() / 1000
            ));
        }
        if nbytes < 0 && ENCODE_ERR_LOGGED.fetch_add(1, Ordering::Relaxed) < 8 {
            log_line(&format!(
                "WARN: opus_encode_float returned {nbytes} (frame={frame_size} max_data_bytes={max_data_bytes} target_br={}k)",
                hot.effective_mic_bitrate_bps() / 1000
            ));
        }
    }

    if tracked && nbytes > 0 && !data.is_null() {
        let now = unsafe { GetTickCount64() };
        let toc = unsafe { *data };
        let kbps = if frame_size > 0 {
            ((nbytes as u64) * 8 * 48_000 / (frame_size as u64) / 1000) as u32
        } else {
            0
        };
        LAST_FRAME_BYTES.store(nbytes as u32, Ordering::Relaxed);
        LAST_BITRATE_KBPS.store(kbps, Ordering::Relaxed);
        LAST_TOC.store(toc as u32, Ordering::Relaxed);
        LAST_ENCODE_TICK.store(now, Ordering::Release);
        if clipped_any {
            LAST_CLIP_TICK.store(now, Ordering::Release);
        }

        if frame_idx == 0 || (frame_idx % 150 == 0 && hot.verbose_stats) {
            let toc_stereo = (toc & 0x04) != 0;
            let toc_cfg = toc >> 3;
            let peak_max = metrics.0.max(metrics.1);
            let verdict = if peak_max <= 2e-4 {
                "SILENCE"
            } else if metrics.2 > 1e-4 || metrics.2 > peak_max * 0.02 {
                "TRUE STEREO (L!=R)"
            } else {
                "DUAL-MONO (L==R)"
            };
            log_line(&format!(
                "opus_encode_float [stats]: frame={frame_size} bytes={nbytes} (~{kbps}kbps) toc={toc:#04x} (stereo={toc_stereo} cfg={toc_cfg}) | peakL={:.4} peakR={:.4} corr={:+.2} -> {verdict}",
                metrics.0, metrics.1, metrics.3
            ));
        }
    }

    nbytes
}

// ---------------------------------------------------------------------------
// Self-Mic Test (True Stereo Loopback) & Voice Messages (Stereo Ogg/Opus)
// ---------------------------------------------------------------------------

#[inline]
fn loopback_hooks_ready() -> bool {
    ORIG_TAP_CONSUMER_READ.load(Ordering::Acquire) != 0
        && ORIG_MIX_INTO_OUTPUT.load(Ordering::Acquire) != 0
        && ORIG_MIX_MONO_CONST_GAIN.load(Ordering::Acquire) != 0
}

#[inline]
fn voicemsg_hooks_ready() -> bool {
    ORIG_RAW_OPUS_ENCODER_NEW.load(Ordering::Acquire) != 0
        && ORIG_OGG_OPUS_WRITER_NEW.load(Ordering::Acquire) != 0
        && ORIG_RAW_OPUS_ENCODE_FLOAT.load(Ordering::Acquire) != 0
        && ORIG_TAP_CONSUMER_READ.load(Ordering::Acquire) != 0
}

#[inline]
fn apply_isolated_stereo_dsp(
    src: &[f32],
    dst: &mut [f32],
    scratch_out: &mut [f32],
    dsp_state: &mut dsp::DspState,
    last_gain: &mut f32,
    frames: usize,
    hot: &HotConfig,
) {
    let n = frames * 2;
    if hot.enabled {
        let target_gain = f32::from_bits(GAIN_MULT_BITS.load(Ordering::Relaxed));
        let prev_gain = *last_gain;
        let dsp_cfg = dsp::HotDspConfig::load();
        let need = dsp_cfg.is_active()
            || (target_gain - prev_gain).abs() > 1e-4
            || (target_gain - 1.0).abs() > 1e-4;
        if need {
            let _ = dsp_state.process_frame(
                &src[..n],
                &mut scratch_out[..n],
                frames,
                &dsp_cfg,
                prev_gain,
                target_gain,
            );
            *last_gain = target_gain;
            dst[..n].copy_from_slice(&scratch_out[..n]);
            return;
        }
    }
    dst[..n].copy_from_slice(&src[..n]);
}

#[inline]
fn take_tls_loopback_stereo(src_buf: *const f32, dst: &mut [f32; 960]) -> Option<usize> {
    TLS_STEREO_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.lb_ready && src_buf as usize == s.lb_src && s.lb_len <= dst.len() {
            let len = s.lb_len;
            dst[..len].copy_from_slice(&s.lb_buf[..len]);
            s.lb_ready = false;
            Some(len)
        } else {
            None
        }
    })
}

unsafe fn apply_voicemsg_opus_ctls(ctl: FnOpusEncoderCtl, st: *mut c_void, hot: &HotConfig) {
    let _ = unsafe { ctl(st, opus::OPUS_SET_FORCE_CHANNELS, 2, 0) };
    let _ = unsafe { ctl(st, opus::OPUS_SET_BITRATE, hot.voice_msg_bitrate_bps(), 0) };
    if hot.force_celt {
        let _ = unsafe { ctl(st, opus::OPUS_SET_FORCE_MODE, opus::MODE_CELT_ONLY, 0) };
    }
    if hot.music_signal {
        let _ = unsafe { ctl(st, opus::OPUS_SET_SIGNAL, opus::OPUS_SIGNAL_MUSIC, 0) };
    }
    let _ = unsafe { ctl(st, opus::OPUS_SET_MAX_BANDWIDTH, opus::OPUS_BANDWIDTH_FULLBAND, 0) };
    let _ = unsafe { ctl(st, opus::OPUS_SET_BANDWIDTH, opus::OPUS_BANDWIDTH_FULLBAND, 0) };
    let _ = unsafe { ctl(st, opus::OPUS_SET_DTX, 0, 0) };
    let _ = unsafe { ctl(st, opus::OPUS_SET_COMPLEXITY, hot.complexity.min(10) as usize, 0) };
    let _ = unsafe { ctl(st, opus::OPUS_SET_LSB_DEPTH, hot.lsb_depth.clamp(8, 24) as usize, 0) };
}

unsafe extern "C" fn detour_create_tap(
    out: *mut u8,
    point: u8,
    mut channels: u16,
    buffer_ms: u32,
) -> *mut u8 {
    let hot = HotConfig::load();
    if point == 1 && channels == 1 {
        if hot.mic_test_stereo && loopback_hooks_ready() && buffer_ms == 200 {
            channels = 2;
            log_line("[mictest] create_tap(loopback): upgraded Mic Test tap channels 1 -> 2 (200ms stereo ring)");
        } else if hot.voice_msg_stereo && voicemsg_hooks_ready() && buffer_ms == 2000 {
            channels = 2;
            log_line("[voicemsg] create_tap(voice_msg): upgraded Voice Message tap channels 1 -> 2 (2000ms stereo ring)");
        }
    }
    let orig: FnCreateTap = unsafe { core::mem::transmute(ORIG_CREATE_TAP.load(Ordering::Acquire)) };
    unsafe { orig(out, point, channels, buffer_ms) }
}

unsafe extern "C" fn detour_tap_consumer_read(
    consumer: *mut u8,
    dst: *mut f32,
    len: usize,
) -> bool {
    let orig: FnTapConsumerRead =
        unsafe { core::mem::transmute(ORIG_TAP_CONSUMER_READ.load(Ordering::Acquire)) };
    if consumer.is_null() || dst.is_null() {
        return unsafe { orig(consumer, dst, len) };
    }

    let ch_off = TAP_CONSUMER_CH_OFF.load(Ordering::Relaxed);
    let tap_ch = unsafe { *(consumer.add(ch_off) as *const u16) };
    let hot = HotConfig::load();

    // Case 1: Self-Mic Test loopback consumer (expects 480 mono floats; stereo is 960)
    if tap_ch == 2 && len == 480 {
        let mut raw = [0.0f32; 960];
        let ok = unsafe { orig(consumer, raw.as_mut_ptr(), 960) };
        TLS_STEREO_SCRATCH.with(|cell| {
            let mut s = cell.borrow_mut();
            if ok {
                let TlsStereoScratch {
                    lb_buf,
                    lb_dsp,
                    lb_dsp_out,
                    lb_last_gain,
                    ..
                } = &mut **s;
                apply_isolated_stereo_dsp(&raw, lb_buf, lb_dsp_out, lb_dsp, lb_last_gain, 480, &hot);
                // Feed live L/R peak & stereo correlation meters while running Self-Mic Test
                let m = dsp::stereo_metrics_full(&lb_buf[..960]);
                LAST_PEAK_L.store(m.0.to_bits(), Ordering::Relaxed);
                LAST_PEAK_R.store(m.1.to_bits(), Ordering::Relaxed);
                let pmax = m.0.max(m.1);
                if pmax > 2e-4 {
                    let is_st = m.2 > 1e-4 || m.2 > pmax * 0.02;
                    LAST_TRUE_STEREO.store(is_st, Ordering::Relaxed);
                    LAST_CORRELATION.store(m.3.to_bits(), Ordering::Relaxed);
                }
                LAST_ENCODE_TICK.store(unsafe { GetTickCount64() }, Ordering::Release);
                s.lb_ready = true;
                s.lb_src = dst as usize;
                s.lb_len = 960;
            } else {
                s.lb_ready = false;
            }
        });
        return ok;
    }

    // Case 2: Voice Message writer thread reading 20ms frame (`tap_ch == 2` up to `1920`, or mono fallback `960`)
    let ok = unsafe { orig(consumer, dst, len) };
    if ok
        && hot.voice_msg_stereo
        && ((tap_ch == 2 && len > 0 && len <= 1920 && (len & 1) == 0 && len != 480)
            || (tap_ch == 1 && len == 960))
    {
        let slice = unsafe { core::slice::from_raw_parts(dst, len) };
        TLS_STEREO_SCRATCH.with(|cell| {
            let mut s = cell.borrow_mut();
            if tap_ch == 2 {
                s.vm_buf[..len].copy_from_slice(slice);
                if len < 1920 {
                    s.vm_buf[len..1920].fill(0.0);
                }
            } else {
                for i in 0..960 {
                    let v = slice[i];
                    s.vm_buf[i * 2] = v;
                    s.vm_buf[i * 2 + 1] = v;
                }
            }
            s.vm_ready = true;
        });
    }
    ok
}

unsafe extern "C" fn detour_mix_mono_const_gain(
    mode: u8,
    out_buf: *mut f32,
    out_len: usize,
    src_buf: *const f32,
    src_len: usize,
    gain_pair: u64,
) {
    let mut local_stereo = [0.0f32; 960];
    if let Some(stereo_len) = take_tls_loopback_stereo(src_buf, &mut local_stereo) {
        let mix_addr = ORIG_MIX_INTO_OUTPUT.load(Ordering::Acquire);
        if mix_addr != 0 {
            let gain = f32::from_bits(gain_pair as u32);
            let orig_mix: FnMixIntoOutput = unsafe { core::mem::transmute(mix_addr) };
            if STEREO_MIC_TEST_FRAMES.fetch_add(1, Ordering::Relaxed) == 0 {
                log_line("[mictest] Active: mixing true 48 kHz 2ch stereo into Mic Test output!");
            }
            unsafe {
                orig_mix(mode, out_buf, out_len, local_stereo.as_ptr(), stereo_len, 2, 2, gain, gain);
            }
            return;
        }
    }

    let orig: FnMixMonoConstGain =
        unsafe { core::mem::transmute(ORIG_MIX_MONO_CONST_GAIN.load(Ordering::Acquire)) };
    unsafe { orig(mode, out_buf, out_len, src_buf, src_len, gain_pair) };
}

unsafe extern "C" fn detour_mix_into_output(
    mode: u8,
    out_buf: *mut f32,
    out_len: usize,
    src_buf: *const f32,
    src_len: usize,
    src_ch: usize,
    out_ch: usize,
    prev_gain: f32,
    target_gain: f32,
) {
    let orig: FnMixIntoOutput =
        unsafe { core::mem::transmute(ORIG_MIX_INTO_OUTPUT.load(Ordering::Acquire)) };
    if src_ch == 1 {
        let mut local_stereo = [0.0f32; 960];
        if let Some(stereo_len) = take_tls_loopback_stereo(src_buf, &mut local_stereo) {
            STEREO_MIC_TEST_FRAMES.fetch_add(1, Ordering::Relaxed);
            unsafe {
                orig(
                    mode,
                    out_buf,
                    out_len,
                    local_stereo.as_ptr(),
                    stereo_len,
                    2,
                    out_ch,
                    prev_gain,
                    target_gain,
                );
            }
            return;
        }
    }

    unsafe { orig(mode, out_buf, out_len, src_buf, src_len, src_ch, out_ch, prev_gain, target_gain) };
}

unsafe extern "C" fn detour_raw_opus_encoder_new(
    out: *mut u8,
    sr_enum: u8,
    ch_enum: u8,
    app_enum: u8,
) -> *mut u8 {
    let orig: FnRawOpusEncoderNew =
        unsafe { core::mem::transmute(ORIG_RAW_OPUS_ENCODER_NEW.load(Ordering::Acquire)) };
    let from_voice_call = IN_VOICE_OPUS_ENCODER_NEW.with(|c| c.get());
    let hot = HotConfig::load();

    if !from_voice_call
        && hot.voice_msg_stereo
        && voicemsg_hooks_ready()
        && sr_enum == 4
        && ch_enum == 0
        && app_enum == 0
    {
        IN_VOICEMSG_ENCODER_NEW.with(|c| c.set(true));
        let ret = unsafe { orig(out, sr_enum, 1 /* Stereo */, 1 /* Audio */) };
        IN_VOICEMSG_ENCODER_NEW.with(|c| c.set(false));

        let raw_st_off = RAW_OPUS_ST_OFF.load(Ordering::Relaxed);
        let raw_ch_off = RAW_OPUS_CH_OFF.load(Ordering::Relaxed);
        if !out.is_null() && unsafe { *out.add(raw_ch_off) } == 1 {
            let raw_st = unsafe { *(out.add(raw_st_off) as *const *mut c_void) };
            if !raw_st.is_null() {
                track_voicemsg_encoder(raw_st);
                let ctl_addr = ORIG_OPUS_ENCODER_CTL.load(Ordering::Acquire);
                if ctl_addr != 0 {
                    let ctl: FnOpusEncoderCtl = unsafe { core::mem::transmute(ctl_addr) };
                    unsafe { apply_voicemsg_opus_ctls(ctl, raw_st, &hot) };
                }
                log_line(&format!(
                    "[voicemsg] Created 2ch stereo Voice Message Opus encoder @ {raw_st:?} (br={}kbps)",
                    hot.voice_msg_bitrate_kbps
                ));
            }
        }
        return ret;
    }

    unsafe { orig(out, sr_enum, ch_enum, app_enum) }
}

unsafe extern "C" fn detour_ogg_opus_writer_new(
    out: *mut u8,
    writer: *mut u8,
    serial: u32,
    header_cfg: *mut u8,
) -> *mut u8 {
    let hot = HotConfig::load();
    if hot.voice_msg_stereo && voicemsg_hooks_ready() && !header_cfg.is_null() {
        let off = OGG_HEADER_CH_OFF.load(Ordering::Relaxed);
        let ch_ptr = unsafe { header_cfg.add(off) };
        if unsafe { *ch_ptr } == 1 {
            unsafe { *ch_ptr = 2 };
            log_line("[voicemsg] OggOpusWriter::new: set OpusHead channels 1 -> 2");
        }
    }
    let orig: FnOggOpusWriterNew =
        unsafe { core::mem::transmute(ORIG_OGG_OPUS_WRITER_NEW.load(Ordering::Acquire)) };
    unsafe { orig(out, writer, serial, header_cfg) }
}

unsafe extern "C" fn detour_raw_opus_encode_float(
    out: *mut u8,
    enc: *mut u8,
    pcm_ptr: *const f32,
    pcm_len: usize,
    out_buf: *mut u8,
    out_cap: usize,
) -> *mut u8 {
    let orig: FnRawOpusEncodeFloat =
        unsafe { core::mem::transmute(ORIG_RAW_OPUS_ENCODE_FLOAT.load(Ordering::Acquire)) };
    let raw_st_off = RAW_OPUS_ST_OFF.load(Ordering::Relaxed);
    let raw_ch_off = RAW_OPUS_CH_OFF.load(Ordering::Relaxed);
    if !enc.is_null() && unsafe { *enc.add(raw_ch_off) } == 1 && pcm_len == 960 {
        let raw_st = unsafe { *(enc.add(raw_st_off) as *const *mut c_void) };
        if is_voicemsg_encoder(raw_st) {
            let hot = HotConfig::load();
            let mut local_stereo = [0.0f32; 1920];
            let has_frame = TLS_STEREO_SCRATCH.with(|cell| {
                let mut s = cell.borrow_mut();
                if !s.vm_ready {
                    return false;
                }
                s.vm_ready = false;
                let TlsStereoScratch {
                    vm_buf,
                    vm_dsp,
                    vm_dsp_out,
                    vm_last_gain,
                    ..
                } = &mut **s;
                apply_isolated_stereo_dsp(
                    vm_buf,
                    &mut local_stereo,
                    vm_dsp_out,
                    vm_dsp,
                    vm_last_gain,
                    960,
                    &hot,
                );
                true
            });

            if has_frame {
                if STEREO_VOICEMSG_FRAMES.fetch_add(1, Ordering::Relaxed) == 0 {
                    let (pl, pr, pd) = stereo_metrics(&local_stereo);
                    log_line(&format!(
                        "[voicemsg] Encoding true 48 kHz 2ch stereo Ogg/Opus voice message frames (L={pl:.3} R={pr:.3} diff={pd:.3})!"
                    ));
                }
                return unsafe { orig(out, enc, local_stereo.as_ptr(), 1920, out_buf, out_cap) };
            }
            return unsafe { orig(out, enc, ZERO_STEREO_1920.as_ptr(), 1920, out_buf, out_cap) };
        }
    }

    unsafe { orig(out, enc, pcm_ptr, pcm_len, out_buf, out_cap) }
}

// ---------------------------------------------------------------------------
// Module discovery, structural scanning & hook installation
// ---------------------------------------------------------------------------

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

unsafe fn is_leetcord_loaded() -> bool {
    let w1 = wide_z("leetcord_hook.dll");
    let w2 = wide_z("leetcord_hook_v2.dll");
    unsafe { !GetModuleHandleW(w1.as_ptr()).is_null() || !GetModuleHandleW(w2.as_ptr()).is_null() }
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
    let pdata_slice = parse_pe64_pdata(header)
        .map(|(prva, psize, _)| unsafe { core::slice::from_raw_parts(base.add(prva), psize) });
    let resolved = resolve_stereo_hooks_with_pdata(text_slice, text.rva, pdata_slice);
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
            if unsafe { is_leetcord_loaded() } {
                HOOK_CONFLICT.store(true, Ordering::Release);
                log_line("WARNING: leetcord_hook.dll is already loaded and hooked discord_media_core.dll - skipping duplicate stereo hooks.");
                return None;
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

    // 3. Official Discord Phoenix 2.0 loads `discord_media_core.dll` lazily on first voice
    //    channel join or Voice & Video settings open. Wait cleanly until it loads (no timeout).
    WAITING_FOR_MEDIA.store(true, Ordering::Release);
    log_line("Waiting for discord_media_core.dll to load (loads on first voice join / settings open)...");
    let mut ticks: u32 = 0;
    while !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        let sleep_ms = if ticks < 40 { 250 } else { 500 };
        unsafe { Sleep(sleep_ms) };
        ticks = ticks.saturating_add(1);
        let mc = unsafe { GetModuleHandleW(media_core_w.as_ptr()) } as *const u8;
        if !mc.is_null() {
            // Brief settle pause so loader finishes DLL init before we inspect .text
            unsafe { Sleep(100) };
            WAITING_FOR_MEDIA.store(false, Ordering::Release);
            if let Some((rva, len, res)) = unsafe { scan_module_stereo(mc) } {
                if res.resolved_count() > 0 {
                    return Some(("discord_media_core.dll", mc, rva, len, res));
                }
                if unsafe { is_leetcord_loaded() } {
                    HOOK_CONFLICT.store(true, Ordering::Release);
                    log_line("WARNING: leetcord_hook.dll already hooked discord_media_core.dll - skipping duplicate hooks.");
                    return None;
                }
            }
            return None;
        }
    }
    WAITING_FOR_MEDIA.store(false, Ordering::Release);
    None
}

unsafe extern "system" fn init_thread(_param: *mut c_void) -> DWORD {
    if HOOKS_INSTALLED.swap(true, Ordering::AcqRel) {
        return 0;
    }

    let hmod = DLL_HANDLE.load(Ordering::Acquire) as HMODULE;
    let dir = init_dll_dir(hmod);
    let _ = DLL_DIR.set(dir);
    rotate_log_if_large();

    let cfg = reload_config(true);
    let br_str = if cfg.bitrate_kbps == 0 {
        "auto".to_string()
    } else {
        format!("{}k", cfg.bitrate_kbps)
    };
    log_line(&format!(
        "=== phoenix_stereo_hook v{} initialized (by 99f9 - https://github.com/99f9) | enabled={} bitrate={br_str} gain={:+}dB cbr={} celt={} music={} fullband={} disable_dtx={} comp={} lsb={} ui={} ===",
        updater::APP_VERSION,
        cfg.enabled,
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

    // Start overlay UI, WASAPI mic format probe, and async GitHub update check immediately.
    wasapi::trigger_probe_async();
    if cfg.ui_enabled {
        ui::start_ui_thread(hmod);
        log_line("Overlay UI active (Alt+Shift+S hide/show).");
    }

    trigger_update_check_async();
    start_announcement_poller();

    let Some((mod_label, base, text_rva, text_len, resolved)) = (unsafe { locate_audio_module() }) else {
        if !SHUTDOWN_REQUESTED.load(Ordering::Acquire) && !HOOK_CONFLICT.load(Ordering::Acquire) {
            log_line("ERROR: audio hooks could not be resolved in discord_media_core.dll or host module");
        }
        return 1;
    };

    CAPTURE_SR_OFF.store(resolved.capture_sr_off, Ordering::Release);
    CAPTURE_CH_OFF.store(resolved.capture_ch_off, Ordering::Release);
    TAP_CH_OFF.store(resolved.tap_ch_off, Ordering::Release);
    TAP_CONSUMER_CH_OFF.store(resolved.tap_consumer_ch_off, Ordering::Release);
    OGG_HEADER_CH_OFF.store(resolved.ogg_header_ch_off, Ordering::Release);
    SELECTION_STEREO_OFF.store(resolved.selection_stereo_off, Ordering::Release);
    RAW_OPUS_ST_OFF.store(resolved.raw_opus_st_off, Ordering::Release);
    RAW_OPUS_CH_OFF.store(resolved.raw_opus_ch_off, Ordering::Release);
    let is_phoenix_2 = mod_label == "discord_media_core.dll";
    let expected_total = if is_phoenix_2 || resolved.tap_producer_push.is_some() {
        ResolvedStereo::TOTAL_HOOKS
    } else {
        ResolvedStereo::LEGACY_HOOKS
    };
    HOOKS_TOTAL_COUNT.store(expected_total as u32, Ordering::Release);
    log_line(&format!(
        "Audio engine in {mod_label} base={base:?} .text rva={text_rva:#x} len={text_len:#x} | capture_fmt=+{:#x}/+{:#x} tap_ch=+{:#x}/+{:#x} ogg_ch=+{:#x} sel_st=+{:#x} opus_raw=+{:#x}/+{:#x}",
        resolved.capture_sr_off,
        resolved.capture_ch_off,
        resolved.tap_ch_off,
        resolved.tap_consumer_ch_off,
        resolved.ogg_header_ch_off,
        resolved.selection_stereo_off,
        resolved.raw_opus_st_off,
        resolved.raw_opus_ch_off
    ));

    let mut installed = Vec::new();
    let specs: &[(&str, Option<usize>, usize, &AtomicUsize, bool)] = &[
        (
            "opus_encoder_ctl",
            resolved.opus_encoder_ctl,
            detour_opus_encoder_ctl as *const () as usize,
            &ORIG_OPUS_ENCODER_CTL,
            true,
        ),
        (
            "opus_encode_float",
            resolved.opus_encode_float,
            detour_opus_encode_float as *const () as usize,
            &ORIG_OPUS_ENCODE_FLOAT,
            true,
        ),
        (
            "opus_encoder_create",
            resolved.opus_encoder_create,
            detour_opus_encoder_create as *const () as usize,
            &ORIG_OPUS_ENCODER_CREATE,
            true,
        ),
        (
            "OpusEncoder::new",
            resolved.opus_encoder_new,
            detour_opus_encoder_new as *const () as usize,
            &ORIG_OPUS_ENCODER_NEW,
            true,
        ),
        (
            "Conn::set_codecs",
            resolved.conn_set_codecs,
            detour_conn_set_codecs as *const () as usize,
            &ORIG_CONN_SET_CODECS,
            true,
        ),
        (
            "VoiceProcessingStage::configure",
            resolved.voice_proc_configure,
            detour_voice_processing_configure as *const () as usize,
            &ORIG_VOICE_PROC_CONFIGURE,
            true,
        ),
        (
            "AudioProcessing::process_capture",
            resolved.apm_process_capture,
            detour_apm_process_capture as *const () as usize,
            &ORIG_APM_PROCESS_CAPTURE,
            true,
        ),
        (
            "AudioDeviceManager::open_device",
            resolved.audio_dev_open,
            detour_audio_dev_open as *const () as usize,
            &ORIG_AUDIO_DEV_OPEN,
            true,
        ),
        (
            "AudioDeviceManager::reopen_device",
            resolved.audio_dev_reopen,
            detour_audio_dev_reopen as *const () as usize,
            &ORIG_AUDIO_DEV_REOPEN,
            true,
        ),
        (
            "TapProducer::push",
            resolved.tap_producer_push,
            detour_tap_producer_push as *const () as usize,
            &ORIG_TAP_PRODUCER_PUSH,
            is_phoenix_2,
        ),
        (
            "opus::Encoder::new (VoiceMsg)",
            resolved.raw_opus_encoder_new,
            detour_raw_opus_encoder_new as *const () as usize,
            &ORIG_RAW_OPUS_ENCODER_NEW,
            is_phoenix_2,
        ),
        (
            "opus::Encoder::encode_float",
            resolved.raw_opus_encode_float,
            detour_raw_opus_encode_float as *const () as usize,
            &ORIG_RAW_OPUS_ENCODE_FLOAT,
            is_phoenix_2,
        ),
        (
            "OggOpusWriter::new (OpusHead)",
            resolved.ogg_opus_writer_new,
            detour_ogg_opus_writer_new as *const () as usize,
            &ORIG_OGG_OPUS_WRITER_NEW,
            is_phoenix_2,
        ),
        (
            "audio_pipeline::create_tap",
            resolved.create_tap,
            detour_create_tap as *const () as usize,
            &ORIG_CREATE_TAP,
            is_phoenix_2,
        ),
        (
            "TapConsumer::read",
            resolved.tap_consumer_read,
            detour_tap_consumer_read as *const () as usize,
            &ORIG_TAP_CONSUMER_READ,
            is_phoenix_2,
        ),
        (
            "mix_into_output (Loopback)",
            resolved.mix_into_output,
            detour_mix_into_output as *const () as usize,
            &ORIG_MIX_INTO_OUTPUT,
            is_phoenix_2,
        ),
        (
            "mix_mono_const_gain (Loopback)",
            resolved.mix_mono_const_gain,
            detour_mix_mono_const_gain as *const () as usize,
            &ORIG_MIX_MONO_CONST_GAIN,
            is_phoenix_2,
        ),
    ];

    for (name, rva_opt, detour_addr, orig_slot, required) in specs {
        let Some(rva) = *rva_opt else {
            if *required {
                log_line(&format!("ERROR: failed to resolve {name} in {mod_label}"));
            }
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
    HOOKS_ACTIVE_COUNT.store(count as u32, Ordering::Release);
    let _ = INSTALLED_HOOKS.set(Mutex::new(installed));

    log_line(&format!(
        "Ready: {count}/{expected_total} hooks active in {mod_label}. Join or rejoin a voice channel to activate stereo."
    ));
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst_dll: HMODULE,
    fdw_reason: DWORD,
    lpv_reserved: *mut c_void,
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
            SHUTDOWN_REQUESTED.store(true, Ordering::Release);
            // When `lpv_reserved != null`, the process is terminating: never call SuspendThread,
            // Mutex::lock, or UI/GDI teardown under the Windows Loader Lock (prevents exit deadlocks).
            if lpv_reserved.is_null() {
                ui::stop_ui_thread();
                if let Some(lock) = INSTALLED_HOOKS.get() {
                    if let Ok(hooks) = lock.try_lock() {
                        for h in hooks.iter().rev() {
                            unsafe { h.restore() };
                        }
                    }
                }
            }
        }
        _ => {}
    }
    TRUE
}
