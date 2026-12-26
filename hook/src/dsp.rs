//! Lock-free, zero-allocation 48 kHz real-time stereo DSP chain for Phoenix Stereo.
//!
//! Runs directly on the audio thread inside `opus_encode_float`:
//!   1. 80 Hz 2nd-order Butterworth High-Pass Filter (rumble removal)
//!   2. Stereo-linked smooth Noise Gate (attack / hold / release)
//!   3. 3-Band Biquad EQ (Low Shelf 120 Hz · Peaking 1200 Hz · High Shelf 6000 Hz)
//!   4. Haas Mono-to-Stereo Widener (0..20 ms delay line)
//!   5. Swap L/R · L/R Pan Balance · Mid/Side Stereo Width (0%..200%)
//!   6. Stereo-linked 3:1 Voice Compressor (threshold -18 dBFS, +3 dB makeup)
//!   7. Smooth ramped dB Gain Booster (-12..+30 dB) + Soft Limiter or Hard Clip Overdrive

use core::f32::consts::PI;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use phoenix_stereo_shared::{
    normalize_gate_boost_x, PanipulatorMode, StereoConfig, GATE_OFF_DB, MAX_BASIQ_DB,
    MAX_CLEANGATE_RANGE_DB, MAX_CLEANGATE_REL_MS, MAX_CLEANGATE_THRESH_DB, MAX_CRYSTAL_KHZ,
    MAX_EQ_DB, MAX_HAAS_MS, MAX_LOVEND_HZ, MAX_LOVEND_OUT, MAX_MID_BOOST_DB, MAX_PITCH_CENTS,
    MAX_PITCH_SEMI, MAX_PRESENCE_DB, MAX_WIDER_HAAS_MS, MAX_WIDER_PCT, MIN_BASIQ_DB,
    MIN_CLEANGATE_RANGE_DB, MIN_CLEANGATE_REL_MS, MIN_CLEANGATE_THRESH_DB, MIN_CRYSTAL_KHZ,
    MIN_EQ_DB, MIN_LOVEND_HZ, MIN_PITCH_CENTS, MIN_PITCH_SEMI,
};

const SAMPLE_RATE: f32 = 48_000.0;

/// Bit-packed DSP parameters stored in a single `AtomicU64` (zero locks on the audio thread).
///
/// Layout:
/// - bits  0..=8  : `stereo_width` (u16, 0..=200)
/// - bits  9..=17 : `balance + 100` (u16, 0..=200)
/// - bits 18..=22 : `haas_ms` (u8, 0..=20)
/// - bits 23..=27 : `eq_bass_db + 12` (u8, 0..=24)
/// - bits 28..=32 : `eq_mid_db + 12` (u8, 0..=24)
/// - bits 33..=37 : `eq_treble_db + 12` (u8, 0..=24)
/// - bits 38..=44 : `gate_db + 60` (u8, 0..=45; 0 = OFF)
/// - bit  45      : `swap_lr`
/// - bit  46      : `hpf_enabled`
/// - bit  47      : `compressor`
/// - bit  48      : `hard_clip`
/// - bits 49..=53 : `gate_boost_x` (u8: `1`, `2`, `5`, `10`, `20` — unclamped Opus float overdrive)
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HotDspConfig {
    pub stereo_width: u16,
    pub balance: i16,
    pub haas_ms: u8,
    pub eq_bass_db: i8,
    pub eq_mid_db: i8,
    pub eq_treble_db: i8,
    pub gate_db: i16,
    pub swap_lr: bool,
    pub hpf_enabled: bool,
    pub compressor: bool,
    pub hard_clip: bool,
    pub gate_boost_x: u8,
}

/// Sentinel bit indicating `HOT_DSP` has been initialized (prevents collision with valid all-zero settings).
const HOT_DSP_INIT_BIT: u64 = 1u64 << 63;

static HOT_DSP: AtomicU64 = AtomicU64::new(0);

impl HotDspConfig {
    pub fn pack(cfg: &StereoConfig) -> u64 {
        let w = (cfg.stereo_width.min(200) as u64) & 0x1FF;
        let bal = ((cfg.balance.clamp(-100, 100) + 100) as u64) & 0x1FF;
        let haas = (cfg.haas_ms.min(MAX_HAAS_MS) as u64) & 0x1F;
        let bass = ((cfg.eq_bass_db.clamp(MIN_EQ_DB, MAX_EQ_DB) + 12) as u64) & 0x1F;
        let mid = ((cfg.eq_mid_db.clamp(MIN_EQ_DB, MAX_EQ_DB) + 12) as u64) & 0x1F;
        let treb = ((cfg.eq_treble_db.clamp(MIN_EQ_DB, MAX_EQ_DB) + 12) as u64) & 0x1F;
        let gate = ((cfg.gate_db.clamp(GATE_OFF_DB, -15) - GATE_OFF_DB) as u64) & 0x7F;

        let mut bits = HOT_DSP_INIT_BIT
            | w
            | (bal << 9)
            | (haas << 18)
            | (bass << 23)
            | (mid << 28)
            | (treb << 33)
            | (gate << 38);
        if cfg.swap_lr {
            bits |= 1 << 45;
        }
        if cfg.hpf_enabled {
            bits |= 1 << 46;
        }
        if cfg.compressor {
            bits |= 1 << 47;
        }
        if cfg.hard_clip {
            bits |= 1 << 48;
        }
        let gbx = (normalize_gate_boost_x(cfg.gate_boost_x) as u64) & 0x1F;
        bits |= gbx << 49;
        bits
    }

    pub fn store_from(cfg: &StereoConfig) {
        HOT_DSP.store(Self::pack(cfg), Ordering::Release);
    }

    #[inline]
    pub fn load() -> Self {
        let bits = HOT_DSP.load(Ordering::Relaxed);
        if (bits & HOT_DSP_INIT_BIT) == 0 && bits == 0 {
            return Self::default_passthrough();
        }
        Self::unpack(bits)
    }

    #[inline]
    pub fn unpack(bits: u64) -> Self {
        Self {
            stereo_width: (bits & 0x1FF) as u16,
            balance: (((bits >> 9) & 0x1FF) as i16) - 100,
            haas_ms: ((bits >> 18) & 0x1F) as u8,
            eq_bass_db: (((bits >> 23) & 0x1F) as i8) - 12,
            eq_mid_db: (((bits >> 28) & 0x1F) as i8) - 12,
            eq_treble_db: (((bits >> 33) & 0x1F) as i8) - 12,
            gate_db: (((bits >> 38) & 0x7F) as i16) + GATE_OFF_DB,
            swap_lr: (bits & (1 << 45)) != 0,
            hpf_enabled: (bits & (1 << 46)) != 0,
            compressor: (bits & (1 << 47)) != 0,
            hard_clip: (bits & (1 << 48)) != 0,
            gate_boost_x: normalize_gate_boost_x(((bits >> 49) & 0x1F) as u8),
        }
    }

    #[inline]
    pub const fn default_passthrough() -> Self {
        Self {
            stereo_width: 100,
            balance: 0,
            haas_ms: 0,
            eq_bass_db: 0,
            eq_mid_db: 0,
            eq_treble_db: 0,
            gate_db: GATE_OFF_DB,
            swap_lr: false,
            hpf_enabled: false,
            compressor: false,
            hard_clip: false,
            gate_boost_x: 1,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.stereo_width != 100
            || self.balance != 0
            || self.haas_ms > 0
            || self.eq_bass_db != 0
            || self.eq_mid_db != 0
            || self.eq_treble_db != 0
            || self.gate_db > GATE_OFF_DB
            || self.swap_lr
            || self.hpf_enabled
            || self.compressor
            || self.hard_clip
            || self.gate_boost_x > 1
            || HotLoudMicConfig::load().is_active()
            || HotPluginsConfig::load().is_active()
    }
}

/// Bit-packed LoudMic engine parameters stored in a dedicated `AtomicU64` (zero audio-thread locks).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HotLoudMicConfig {
    pub enabled: bool,
    pub maximizer: bool,
    pub ott: bool,
    pub presence: bool,
    pub saturator: bool,
    pub mid_boost: bool,
    pub raw_apm: bool,
    pub ear_focus: bool,
    pub max_amount: u8,
    pub ott_amount: u8,
    pub presence_db: u8,
    pub sat_drive: u8,
    pub mid_boost_db: u8,
    pub ear_focus_amt: u8,
}

const HOT_LOUDMIC_INIT_BIT: u64 = 1u64 << 63;
static HOT_LOUDMIC: AtomicU64 = AtomicU64::new(0);

impl HotLoudMicConfig {
    pub fn pack(cfg: &StereoConfig) -> u64 {
        let mut bits = HOT_LOUDMIC_INIT_BIT;
        if cfg.loudmic_enabled { bits |= 1 << 0; }
        if cfg.loud_maximizer { bits |= 1 << 1; }
        if cfg.loud_ott { bits |= 1 << 2; }
        if cfg.loud_presence { bits |= 1 << 3; }
        if cfg.loud_saturator { bits |= 1 << 4; }
        if cfg.loud_mid_boost { bits |= 1 << 5; }
        if cfg.loud_raw_apm { bits |= 1 << 6; }
        if cfg.loud_ear_focus { bits |= 1 << 7; }
        bits |= ((cfg.loud_max_amount.min(100) as u64) & 0x7F) << 8;
        bits |= ((cfg.loud_ott_amount.min(100) as u64) & 0x7F) << 15;
        bits |= ((cfg.loud_presence_db.min(MAX_PRESENCE_DB) as u64) & 0x0F) << 22;
        bits |= ((cfg.loud_sat_drive.min(100) as u64) & 0x7F) << 26;
        bits |= ((cfg.loud_mid_boost_db.min(MAX_MID_BOOST_DB) as u64) & 0x0F) << 33;
        bits |= ((cfg.loud_ear_focus_amt.min(100) as u64) & 0x7F) << 37;
        bits
    }

    pub fn store_from(cfg: &StereoConfig) {
        HOT_LOUDMIC.store(Self::pack(cfg), Ordering::Release);
    }

    #[inline]
    pub fn load() -> Self {
        let bits = HOT_LOUDMIC.load(Ordering::Relaxed);
        if (bits & HOT_LOUDMIC_INIT_BIT) == 0 && bits == 0 {
            return Self::default_off();
        }
        Self::unpack(bits)
    }

    #[inline]
    pub fn raw_apm_active() -> bool {
        let c = Self::load();
        c.enabled && c.raw_apm
    }

    #[inline]
    pub fn unpack(bits: u64) -> Self {
        Self {
            enabled: (bits & (1 << 0)) != 0,
            maximizer: (bits & (1 << 1)) != 0,
            ott: (bits & (1 << 2)) != 0,
            presence: (bits & (1 << 3)) != 0,
            saturator: (bits & (1 << 4)) != 0,
            mid_boost: (bits & (1 << 5)) != 0,
            raw_apm: (bits & (1 << 6)) != 0,
            ear_focus: (bits & (1 << 7)) != 0,
            max_amount: (((bits >> 8) & 0x7F) as u8).min(100),
            ott_amount: (((bits >> 15) & 0x7F) as u8).min(100),
            presence_db: (((bits >> 22) & 0x0F) as u8).min(MAX_PRESENCE_DB),
            sat_drive: (((bits >> 26) & 0x7F) as u8).min(100),
            mid_boost_db: (((bits >> 33) & 0x0F) as u8).min(MAX_MID_BOOST_DB),
            ear_focus_amt: (((bits >> 37) & 0x7F) as u8).min(100),
        }
    }

    #[inline]
    pub const fn default_off() -> Self {
        Self {
            enabled: false,
            maximizer: true,
            ott: true,
            presence: true,
            saturator: true,
            mid_boost: false,
            raw_apm: true,
            ear_focus: false,
            max_amount: 65,
            ott_amount: 50,
            presence_db: 5,
            sat_drive: 35,
            mid_boost_db: 3,
            ear_focus_amt: 75,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled
            && ((self.maximizer && self.max_amount > 0)
                || (self.ott && self.ott_amount > 0)
                || self.presence
                || (self.saturator && self.sat_drive > 0)
                || (self.mid_boost && self.mid_boost_db > 0)
                || (self.ear_focus && self.ear_focus_amt > 0))
    }
}

/// Live lock-free CleanGate telemetry for the VST visualizer (`open`, `gr_db`, `in_peak`).
static CLEANGATE_OPEN: AtomicBool = AtomicBool::new(true);
static CLEANGATE_GR_X10: AtomicU32 = AtomicU32::new(0);
static CLEANGATE_IN_X1000: AtomicU32 = AtomicU32::new(0);

#[inline]
pub fn cleangate_telemetry() -> (bool, f32, f32) {
    let open = CLEANGATE_OPEN.load(Ordering::Relaxed);
    let gr_db = (CLEANGATE_GR_X10.load(Ordering::Relaxed) as f32) / 10.0;
    let in_peak = (CLEANGATE_IN_X1000.load(Ordering::Relaxed) as f32) / 1000.0;
    (open, gr_db, in_peak)
}

/// Bit-packed parameters for all 7 built-in virtual VST studio plugins (`BasiQ`, `LoVend`,
/// `Wider + Haas`, `Panipulator`, `PitchProof`, `CleanGate`, `Crystal`) across three lock-free
/// `AtomicU64` words.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HotPluginsConfig {
    pub basiq_enabled: bool,
    pub basiq_low: i8,
    pub basiq_mid: i8,
    pub basiq_high: i8,
    pub basiq_level: i8,
    pub lovend_enabled: bool,
    pub lovend_boost: u8,
    pub lovend_freq_hz: u8,
    pub lovend_output: u8,
    pub wider_enabled: bool,
    pub wider_amount: u8,
    pub wider_haas_ms: u8,
    pub panip_enabled: bool,
    pub panip_mode: u8,
    pub panip_flip_l: bool,
    pub panip_flip_r: bool,
    pub panip_pan: i8,
    pub pitch_enabled: bool,
    pub pitch_semitones: i8,
    pub pitch_blend: u8,
    pub pitch_detune_cents: i8,
    pub cgate_enabled: bool,
    pub cgate_thresh_db: i8,
    pub cgate_range_db: i8,
    pub cgate_release_ms: u16,
    pub cgate_comp_pct: u8,
    pub cgate_hpf: bool,
    pub crystal_enabled: bool,
    pub crystal_amount: u8,
    pub crystal_freq_khz: u8,
    pub crystal_deharsh: u8,
    pub crystal_hpf: bool,
}

const HOT_PLUG_INIT_BIT: u64 = 1u64 << 63;
static HOT_PLUGINS_A: AtomicU64 = AtomicU64::new(0);
static HOT_PLUGINS_B: AtomicU64 = AtomicU64::new(0);
static HOT_PLUGINS_C: AtomicU64 = AtomicU64::new(0);

impl HotPluginsConfig {
    pub fn pack(cfg: &StereoConfig) -> (u64, u64, u64) {
        let mut a = HOT_PLUG_INIT_BIT;
        if cfg.basiq_enabled { a |= 1 << 0; }
        let bl = (cfg.basiq_low.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB) - MIN_BASIQ_DB) as u64;
        let bm = (cfg.basiq_mid.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB) - MIN_BASIQ_DB) as u64;
        let bh = (cfg.basiq_high.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB) - MIN_BASIQ_DB) as u64;
        let blv = (cfg.basiq_level.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB) - MIN_BASIQ_DB) as u64;
        a |= (bl & 0x1F) << 1;
        a |= (bm & 0x1F) << 6;
        a |= (bh & 0x1F) << 11;
        a |= (blv & 0x1F) << 16;
        if cfg.lovend_enabled { a |= 1 << 21; }
        a |= ((cfg.lovend_boost.min(100) as u64) & 0x7F) << 22;
        a |= ((cfg.lovend_freq_hz.clamp(MIN_LOVEND_HZ, MAX_LOVEND_HZ) as u64) & 0x7F) << 29;
        a |= ((cfg.lovend_output.min(MAX_LOVEND_OUT) as u64) & 0xFF) << 36;
        if cfg.wider_enabled { a |= 1 << 44; }
        a |= ((cfg.wider_amount.min(MAX_WIDER_PCT) as u64) & 0xFF) << 45;
        a |= ((cfg.wider_haas_ms.min(MAX_WIDER_HAAS_MS) as u64) & 0x1F) << 53;

        let mut b = HOT_PLUG_INIT_BIT;
        if cfg.panip_enabled { b |= 1 << 0; }
        b |= ((cfg.panip_mode.min(5) as u64) & 0x07) << 1;
        if cfg.panip_flip_l { b |= 1 << 4; }
        if cfg.panip_flip_r { b |= 1 << 5; }
        let pan = (cfg.panip_pan.clamp(-100, 100) as i16 + 100) as u64;
        b |= (pan & 0xFF) << 6;
        if cfg.pitch_enabled { b |= 1 << 14; }
        let semi = (cfg.pitch_semitones.clamp(MIN_PITCH_SEMI, MAX_PITCH_SEMI) - MIN_PITCH_SEMI) as u64;
        let cents = (cfg.pitch_detune_cents.clamp(MIN_PITCH_CENTS, MAX_PITCH_CENTS) - MIN_PITCH_CENTS) as u64;
        b |= (semi & 0x1F) << 15;
        b |= ((cfg.pitch_blend.min(100) as u64) & 0x7F) << 20;
        b |= (cents & 0x7F) << 27;

        let mut c = HOT_PLUG_INIT_BIT;
        if cfg.cgate_enabled { c |= 1 << 0; }
        let cg_th = (cfg.cgate_thresh_db.clamp(MIN_CLEANGATE_THRESH_DB, MAX_CLEANGATE_THRESH_DB)
            - MIN_CLEANGATE_THRESH_DB) as u64;
        let cg_rg = (cfg.cgate_range_db.clamp(MIN_CLEANGATE_RANGE_DB, MAX_CLEANGATE_RANGE_DB)
            - MIN_CLEANGATE_RANGE_DB) as u64;
        let cg_rel = cfg.cgate_release_ms.clamp(MIN_CLEANGATE_REL_MS, MAX_CLEANGATE_REL_MS) as u64;
        c |= (cg_th & 0x3F) << 1;
        c |= (cg_rg & 0x7F) << 7;
        c |= (cg_rel & 0x1FF) << 14;
        c |= ((cfg.cgate_comp_pct.min(100) as u64) & 0x7F) << 23;
        if cfg.cgate_hpf { c |= 1 << 30; }
        if cfg.crystal_enabled { c |= 1 << 31; }
        c |= ((cfg.crystal_amount.min(100) as u64) & 0x7F) << 32;
        c |= ((cfg.crystal_freq_khz.clamp(MIN_CRYSTAL_KHZ, MAX_CRYSTAL_KHZ) as u64) & 0x0F) << 39;
        c |= ((cfg.crystal_deharsh.min(100) as u64) & 0x7F) << 43;
        if cfg.crystal_hpf { c |= 1 << 50; }
        (a, b, c)
    }

    pub fn store_from(cfg: &StereoConfig) {
        let (a, b, c) = Self::pack(cfg);
        HOT_PLUGINS_A.store(a, Ordering::Release);
        HOT_PLUGINS_B.store(b, Ordering::Release);
        HOT_PLUGINS_C.store(c, Ordering::Release);
    }

    #[inline]
    pub fn load() -> Self {
        let a = HOT_PLUGINS_A.load(Ordering::Relaxed);
        let b = HOT_PLUGINS_B.load(Ordering::Relaxed);
        let c = HOT_PLUGINS_C.load(Ordering::Relaxed);
        if (a & HOT_PLUG_INIT_BIT) == 0 && a == 0 && (b & HOT_PLUG_INIT_BIT) == 0 && b == 0 && c == 0 {
            return Self::default_off();
        }
        Self::unpack(a, b, c)
    }

    #[inline]
    pub fn unpack(a: u64, b: u64, c: u64) -> Self {
        Self {
            basiq_enabled: (a & (1 << 0)) != 0,
            basiq_low: (((a >> 1) & 0x1F) as i8 + MIN_BASIQ_DB).clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            basiq_mid: (((a >> 6) & 0x1F) as i8 + MIN_BASIQ_DB).clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            basiq_high: (((a >> 11) & 0x1F) as i8 + MIN_BASIQ_DB).clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            basiq_level: (((a >> 16) & 0x1F) as i8 + MIN_BASIQ_DB).clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            lovend_enabled: (a & (1 << 21)) != 0,
            lovend_boost: (((a >> 22) & 0x7F) as u8).min(100),
            lovend_freq_hz: (((a >> 29) & 0x7F) as u8).clamp(MIN_LOVEND_HZ, MAX_LOVEND_HZ),
            lovend_output: (((a >> 36) & 0xFF) as u8).min(MAX_LOVEND_OUT),
            wider_enabled: (a & (1 << 44)) != 0,
            wider_amount: (((a >> 45) & 0xFF) as u8).min(MAX_WIDER_PCT),
            wider_haas_ms: (((a >> 53) & 0x1F) as u8).min(MAX_WIDER_HAAS_MS),
            panip_enabled: (b & (1 << 0)) != 0,
            panip_mode: (((b >> 1) & 0x07) as u8).min(5),
            panip_flip_l: (b & (1 << 4)) != 0,
            panip_flip_r: (b & (1 << 5)) != 0,
            panip_pan: ((((b >> 6) & 0xFF) as i16) - 100).clamp(-100, 100) as i8,
            pitch_enabled: (b & (1 << 14)) != 0,
            pitch_semitones: (((b >> 15) & 0x1F) as i8 + MIN_PITCH_SEMI).clamp(MIN_PITCH_SEMI, MAX_PITCH_SEMI),
            pitch_blend: (((b >> 20) & 0x7F) as u8).min(100),
            pitch_detune_cents: (((b >> 27) & 0x7F) as i8 + MIN_PITCH_CENTS).clamp(MIN_PITCH_CENTS, MAX_PITCH_CENTS),
            cgate_enabled: (c & (1 << 0)) != 0,
            cgate_thresh_db: ((((c >> 1) & 0x3F) as i8) + MIN_CLEANGATE_THRESH_DB)
                .clamp(MIN_CLEANGATE_THRESH_DB, MAX_CLEANGATE_THRESH_DB),
            cgate_range_db: ((((c >> 7) & 0x7F) as i8) + MIN_CLEANGATE_RANGE_DB)
                .clamp(MIN_CLEANGATE_RANGE_DB, MAX_CLEANGATE_RANGE_DB),
            cgate_release_ms: (((c >> 14) & 0x1FF) as u16)
                .clamp(MIN_CLEANGATE_REL_MS, MAX_CLEANGATE_REL_MS),
            cgate_comp_pct: (((c >> 23) & 0x7F) as u8).min(100),
            cgate_hpf: (c & (1 << 30)) != 0,
            crystal_enabled: (c & (1 << 31)) != 0,
            crystal_amount: (((c >> 32) & 0x7F) as u8).min(100),
            crystal_freq_khz: (((c >> 39) & 0x0F) as u8).clamp(MIN_CRYSTAL_KHZ, MAX_CRYSTAL_KHZ),
            crystal_deharsh: (((c >> 43) & 0x7F) as u8).min(100),
            crystal_hpf: (c & (1 << 50)) != 0,
        }
    }

    #[inline]
    pub const fn default_off() -> Self {
        Self {
            basiq_enabled: false,
            basiq_low: 0,
            basiq_mid: 0,
            basiq_high: 0,
            basiq_level: 0,
            lovend_enabled: false,
            lovend_boost: 55,
            lovend_freq_hz: 75,
            lovend_output: 100,
            wider_enabled: false,
            wider_amount: 100,
            wider_haas_ms: 0,
            panip_enabled: false,
            panip_mode: 0,
            panip_flip_l: false,
            panip_flip_r: false,
            panip_pan: 0,
            pitch_enabled: false,
            pitch_semitones: 0,
            pitch_blend: 100,
            pitch_detune_cents: 0,
            cgate_enabled: false,
            cgate_thresh_db: -42,
            cgate_range_db: -60,
            cgate_release_ms: 120,
            cgate_comp_pct: 0,
            cgate_hpf: true,
            crystal_enabled: false,
            crystal_amount: 45,
            crystal_freq_khz: 7,
            crystal_deharsh: 40,
            crystal_hpf: false,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.basiq_enabled
            || self.lovend_enabled
            || (self.wider_enabled && (self.wider_amount > 0 || self.wider_haas_ms > 0))
            || self.panip_enabled
            || (self.pitch_enabled
                && self.pitch_blend > 0
                && (self.pitch_semitones != 0 || self.pitch_detune_cents != 0))
            || self.cgate_enabled
            || (self.crystal_enabled && (self.crystal_amount > 0 || self.crystal_hpf))
    }
}

// ---------------------------------------------------------------------------
// Biquad Filter (Direct Form II Transposed, Stereo Pair)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    fn highpass(freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    fn lowpass(freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) * 0.5) / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: ((1.0 - cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    fn low_shelf(freq_hz: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.05 {
            return Self::identity();
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 * 0.5 * ((a + 1.0 / a) * (1.0 / 0.9 - 1.0) + 2.0).max(0.0).sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn peaking(freq_hz: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.05 {
            return Self::identity();
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn high_shelf(freq_hz: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.05 {
            return Self::identity();
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 * 0.5 * ((a + 1.0 / a) * (1.0 / 0.9 - 1.0) + 2.0).max(0.0).sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn bandpass(freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    fn allpass(freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - alpha) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 + alpha) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }
}

#[derive(Clone, Copy)]
struct StereoBiquad {
    c: BiquadCoeffs,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl StereoBiquad {
    const fn new() -> Self {
        Self {
            c: BiquadCoeffs::identity(),
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let mut yl = self.c.b0 * l + self.z1_l;
        self.z1_l = self.c.b1 * l - self.c.a1 * yl + self.z2_l;
        self.z2_l = self.c.b2 * l - self.c.a2 * yl;

        let mut yr = self.c.b0 * r + self.z1_r;
        self.z1_r = self.c.b1 * r - self.c.a1 * yr + self.z2_r;
        self.z2_r = self.c.b2 * r - self.c.a2 * yr;

        if !yl.is_finite() || !self.z1_l.is_finite() || !self.z2_l.is_finite() {
            yl = 0.0;
            self.z1_l = 0.0;
            self.z2_l = 0.0;
        }
        if !yr.is_finite() || !self.z1_r.is_finite() || !self.z2_r.is_finite() {
            yr = 0.0;
            self.z1_r = 0.0;
            self.z2_r = 0.0;
        }

        (yl, yr)
    }

    fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }
}

// ---------------------------------------------------------------------------
// Persistent Audio-Thread DSP State (zero allocations)
// ---------------------------------------------------------------------------

pub struct DspState {
    hpf: StereoBiquad,
    eq_low: StereoBiquad,
    eq_mid: StereoBiquad,
    eq_high: StereoBiquad,
    hpf_initialized: bool,
    last_bass: i8,
    last_mid: i8,
    last_treble: i8,
    // Noise gate envelope
    gate_gain: f32,
    gate_hold_samples: u32,
    // Compressor envelope
    comp_env: f32,
    // LoudMic engine state (tight 110Hz HPF, 3.2kHz presence EQ, 3-band OTT, saturator DC block, maximizer, Ear Focus)
    loud_hpf: StereoBiquad,
    loud_presence_eq: StereoBiquad,
    loud_ott_lp: StereoBiquad,
    loud_ott_hp: StereoBiquad,
    ear_hpf1: StereoBiquad,
    ear_hpf2: StereoBiquad,
    ear_peak: StereoBiquad,
    ear_lpf: StereoBiquad,
    loud_filters_init: bool,
    last_presence_db: u8,
    last_ear_focus_amt: u8,
    ott_env_low: f32,
    ott_env_mid: f32,
    ott_env_high: f32,
    max_env: f32,
    sat_dc_l: f32,
    sat_dc_r: f32,
    // Built-in Plugin 1: BasiQ (3-band Baxandall EQ)
    basiq_lo: StereoBiquad,
    basiq_mi: StereoBiquad,
    basiq_hi: StereoBiquad,
    last_basiq_low: i8,
    last_basiq_mid: i8,
    last_basiq_high: i8,
    // Built-in Plugin 2: LoVend (sub-bass harmonic enhancer)
    lovend_hpf: StereoBiquad,
    lovend_bp: StereoBiquad,
    lovend_init: bool,
    last_lovend_freq: u8,
    // Built-in Plugin 3: Wider (Infected Mushroom-style mono-compatible all-pass + comb widener + integrated Haas)
    wider_ap1: StereoBiquad,
    wider_ap2: StereoBiquad,
    wider_ap3: StereoBiquad,
    wider_init: bool,
    wider_comb: [f32; 128],
    wider_comb_pos: usize,
    wider_haas_buf: [f32; 2048],
    wider_haas_pos: usize,
    // Built-in Plugin 5: PitchProof (dual-head Hann-windowed granular pitch shifter)
    pitch_buf_l: [f32; 1024],
    pitch_buf_r: [f32; 1024],
    pitch_write_pos: usize,
    pitch_phase: f32,
    // Built-in Plugin 6: CleanGate (transparent hysteresis noise gate + opto vocal compressor)
    cgate_hpf: StereoBiquad,
    cgate_hpf_init: bool,
    cgate_gain: f32,
    cgate_hold: u32,
    cgate_comp_env: f32,
    // Built-in Plugin 7: Crystal (DOTEC-AUDIO DeeCrystal-style clean presence/air exciter + de-harsher)
    crystal_hpf: StereoBiquad,
    crystal_shelf: StereoBiquad,
    crystal_split_hp: StereoBiquad,
    crystal_sheen_hp: StereoBiquad,
    crystal_sib_bp: StereoBiquad,
    crystal_init: bool,
    last_crystal_amt: u8,
    last_crystal_khz: u8,
    crystal_sib_env: f32,
    crystal_dc_l: f32,
    crystal_dc_r: f32,
    // Haas delay line (1024-sample power-of-2 ring buffer; 20ms @ 48kHz = 960 samples)
    haas_buf: [f32; 1024],
    haas_pos: usize,
}

pub struct FrameProcessResult {
    pub clipped: bool,
    pub gate_closed: bool,
}

impl DspState {
    pub const fn new() -> Self {
        Self {
            hpf: StereoBiquad::new(),
            eq_low: StereoBiquad::new(),
            eq_mid: StereoBiquad::new(),
            eq_high: StereoBiquad::new(),
            hpf_initialized: false,
            last_bass: 0,
            last_mid: 0,
            last_treble: 0,
            gate_gain: 1.0,
            gate_hold_samples: 0,
            comp_env: 0.0,
            loud_hpf: StereoBiquad::new(),
            loud_presence_eq: StereoBiquad::new(),
            loud_ott_lp: StereoBiquad::new(),
            loud_ott_hp: StereoBiquad::new(),
            ear_hpf1: StereoBiquad::new(),
            ear_hpf2: StereoBiquad::new(),
            ear_peak: StereoBiquad::new(),
            ear_lpf: StereoBiquad::new(),
            loud_filters_init: false,
            last_presence_db: 0,
            last_ear_focus_amt: 0,
            ott_env_low: 0.0,
            ott_env_mid: 0.0,
            ott_env_high: 0.0,
            max_env: 0.0,
            sat_dc_l: 0.0,
            sat_dc_r: 0.0,
            basiq_lo: StereoBiquad::new(),
            basiq_mi: StereoBiquad::new(),
            basiq_hi: StereoBiquad::new(),
            last_basiq_low: 0,
            last_basiq_mid: 0,
            last_basiq_high: 0,
            lovend_hpf: StereoBiquad::new(),
            lovend_bp: StereoBiquad::new(),
            lovend_init: false,
            last_lovend_freq: 0,
            wider_ap1: StereoBiquad::new(),
            wider_ap2: StereoBiquad::new(),
            wider_ap3: StereoBiquad::new(),
            wider_init: false,
            wider_comb: [0.0; 128],
            wider_comb_pos: 0,
            wider_haas_buf: [0.0; 2048],
            wider_haas_pos: 0,
            pitch_buf_l: [0.0; 1024],
            pitch_buf_r: [0.0; 1024],
            pitch_write_pos: 0,
            pitch_phase: 0.0,
            cgate_hpf: StereoBiquad::new(),
            cgate_hpf_init: false,
            cgate_gain: 1.0,
            cgate_hold: 0,
            cgate_comp_env: 0.0,
            crystal_hpf: StereoBiquad::new(),
            crystal_shelf: StereoBiquad::new(),
            crystal_split_hp: StereoBiquad::new(),
            crystal_sheen_hp: StereoBiquad::new(),
            crystal_sib_bp: StereoBiquad::new(),
            crystal_init: false,
            last_crystal_amt: 255,
            last_crystal_khz: 0,
            crystal_sib_env: 0.0,
            crystal_dc_l: 0.0,
            crystal_dc_r: 0.0,
            haas_buf: [0.0; 1024],
            haas_pos: 0,
        }
    }

    fn sync_filters(&mut self, dsp: &HotDspConfig, loud: &HotLoudMicConfig, plug: &HotPluginsConfig) {
        if dsp.hpf_enabled && !self.hpf_initialized {
            self.hpf.c = BiquadCoeffs::highpass(80.0, 0.7071);
            self.hpf.reset();
            self.hpf_initialized = true;
        }
        if dsp.eq_bass_db != self.last_bass {
            self.eq_low.c = BiquadCoeffs::low_shelf(120.0, dsp.eq_bass_db as f32);
            if dsp.eq_bass_db == 0 {
                self.eq_low.reset();
            }
            self.last_bass = dsp.eq_bass_db;
        }
        if dsp.eq_mid_db != self.last_mid {
            self.eq_mid.c = BiquadCoeffs::peaking(1200.0, 1.0, dsp.eq_mid_db as f32);
            if dsp.eq_mid_db == 0 {
                self.eq_mid.reset();
            }
            self.last_mid = dsp.eq_mid_db;
        }
        if dsp.eq_treble_db != self.last_treble {
            self.eq_high.c = BiquadCoeffs::high_shelf(6000.0, dsp.eq_treble_db as f32);
            if dsp.eq_treble_db == 0 {
                self.eq_high.reset();
            }
            self.last_treble = dsp.eq_treble_db;
        }
        if loud.enabled {
            if !self.loud_filters_init {
                self.loud_hpf.c = BiquadCoeffs::highpass(110.0, 0.7071);
                self.loud_ott_lp.c = BiquadCoeffs::lowpass(200.0, 0.7071);
                self.loud_ott_hp.c = BiquadCoeffs::highpass(3000.0, 0.7071);
                self.ear_hpf1.c = BiquadCoeffs::highpass(220.0, 0.7071);
                self.ear_hpf2.c = BiquadCoeffs::highpass(220.0, 0.7071);
                self.ear_lpf.c = BiquadCoeffs::lowpass(6800.0, 0.80);
                self.loud_hpf.reset();
                self.loud_ott_lp.reset();
                self.loud_ott_hp.reset();
                self.ear_hpf1.reset();
                self.ear_hpf2.reset();
                self.ear_lpf.reset();
                self.loud_filters_init = true;
            }
            let target_pres = if loud.presence { loud.presence_db } else { 0 };
            if target_pres != self.last_presence_db {
                self.loud_presence_eq.c =
                    BiquadCoeffs::peaking(3200.0, 0.85, target_pres as f32);
                if target_pres == 0 {
                    self.loud_presence_eq.reset();
                }
                self.last_presence_db = target_pres;
            }
            let target_ear = if loud.ear_focus { loud.ear_focus_amt } else { 0 };
            if target_ear != self.last_ear_focus_amt {
                let peak_db = 10.0 * (target_ear as f32 / 100.0);
                self.ear_peak.c = BiquadCoeffs::peaking(3300.0, 0.85, peak_db);
                if target_ear == 0 {
                    self.ear_peak.reset();
                }
                self.last_ear_focus_amt = target_ear;
            }
        }
        if plug.basiq_enabled {
            if plug.basiq_low != self.last_basiq_low {
                self.basiq_lo.c = BiquadCoeffs::low_shelf(110.0, plug.basiq_low as f32);
                if plug.basiq_low == 0 { self.basiq_lo.reset(); }
                self.last_basiq_low = plug.basiq_low;
            }
            if plug.basiq_mid != self.last_basiq_mid {
                self.basiq_mi.c = BiquadCoeffs::peaking(1100.0, 0.72, plug.basiq_mid as f32);
                if plug.basiq_mid == 0 { self.basiq_mi.reset(); }
                self.last_basiq_mid = plug.basiq_mid;
            }
            if plug.basiq_high != self.last_basiq_high {
                self.basiq_hi.c = BiquadCoeffs::high_shelf(6500.0, plug.basiq_high as f32);
                if plug.basiq_high == 0 { self.basiq_hi.reset(); }
                self.last_basiq_high = plug.basiq_high;
            }
        }
        if plug.lovend_enabled {
            if !self.lovend_init {
                self.lovend_hpf.c = BiquadCoeffs::highpass(42.0, 0.7071);
                self.lovend_hpf.reset();
                self.lovend_init = true;
            }
            if plug.lovend_freq_hz != self.last_lovend_freq {
                self.lovend_bp.c = BiquadCoeffs::bandpass(plug.lovend_freq_hz as f32, 1.35);
                self.lovend_bp.reset();
                self.last_lovend_freq = plug.lovend_freq_hz;
            }
        }
        if plug.wider_enabled && !self.wider_init {
            self.wider_ap1.c = BiquadCoeffs::allpass(320.0, 0.80);
            self.wider_ap2.c = BiquadCoeffs::allpass(1150.0, 0.80);
            self.wider_ap3.c = BiquadCoeffs::allpass(3600.0, 0.80);
            self.wider_ap1.reset();
            self.wider_ap2.reset();
            self.wider_ap3.reset();
            self.wider_init = true;
        }
        if plug.cgate_enabled && plug.cgate_hpf && !self.cgate_hpf_init {
            self.cgate_hpf.c = BiquadCoeffs::highpass(80.0, 0.7071);
            self.cgate_hpf.reset();
            self.cgate_hpf_init = true;
        }
        if plug.crystal_enabled {
            if !self.crystal_init {
                self.crystal_hpf.c = BiquadCoeffs::highpass(80.0, 0.7071);
                self.crystal_sheen_hp.c = BiquadCoeffs::highpass(2400.0, 0.7071);
                self.crystal_sib_bp.c = BiquadCoeffs::bandpass(7500.0, 1.4);
                self.crystal_hpf.reset();
                self.crystal_sheen_hp.reset();
                self.crystal_sib_bp.reset();
                self.crystal_init = true;
            }
            if plug.crystal_amount != self.last_crystal_amt || plug.crystal_freq_khz != self.last_crystal_khz {
                let fc = (plug.crystal_freq_khz as f32) * 1000.0;
                let shelf_db = 7.5 * (plug.crystal_amount as f32 / 100.0);
                self.crystal_shelf.c = BiquadCoeffs::high_shelf(fc, shelf_db);
                self.crystal_split_hp.c = BiquadCoeffs::highpass((fc * 0.65).max(2000.0), 0.7071);
                if plug.crystal_amount == 0 {
                    self.crystal_shelf.reset();
                }
                self.last_crystal_amt = plug.crystal_amount;
                self.last_crystal_khz = plug.crystal_freq_khz;
            }
        }
    }

    /// Processes an interleaved stereo 48 kHz frame from `src` into `dst`.
    pub fn process_frame(
        &mut self,
        src: &[f32],
        dst: &mut [f32],
        frames: usize,
        dsp: &HotDspConfig,
        prev_gain: f32,
        target_gain: f32,
    ) -> FrameProcessResult {
        let loud = HotLoudMicConfig::load();
        let plug = HotPluginsConfig::load();
        self.sync_filters(dsp, &loud, &plug);

        let use_loud_pres = loud.enabled && loud.presence;
        let use_loud_ott = loud.enabled && loud.ott && loud.ott_amount > 0;
        let ott_wet = (loud.ott_amount as f32) / 100.0;
        let use_loud_mid = loud.enabled && loud.mid_boost && loud.mid_boost_db > 0;
        let loud_mid_gain = if use_loud_mid {
            10.0f32.powf((loud.mid_boost_db as f32) / 20.0)
        } else {
            1.0
        };
        let use_loud_sat = loud.enabled && loud.saturator && loud.sat_drive > 0;
        let sat_wet = (loud.sat_drive as f32) / 100.0;
        let sat_drive = 1.0 + 4.5 * sat_wet;
        let use_loud_max = loud.enabled && loud.maximizer && loud.max_amount > 0;
        let max_amt = (loud.max_amount as f32) / 100.0;
        let max_pre_gain = 1.0 + 3.0 * max_amt; // up to +12 dB drive into fast brickwall maximizer
        let use_ear_focus = loud.enabled && loud.ear_focus && loud.ear_focus_amt > 0;
        let ear_wet = (loud.ear_focus_amt as f32) / 100.0;

        // Precompute built-in plugin constants (zero per-sample pow/trig overhead)
        let use_pitch = plug.pitch_enabled
            && plug.pitch_blend > 0
            && (plug.pitch_semitones != 0 || plug.pitch_detune_cents != 0);
        let pitch_wet = (plug.pitch_blend as f32) / 100.0;
        let pitch_phase_inc = if use_pitch {
            let semi = (plug.pitch_semitones as f32) + (plug.pitch_detune_cents as f32) / 100.0;
            let ratio = 2.0f32.powf(semi / 12.0);
            (1.0 - ratio) / 1024.0
        } else {
            0.0
        };
        let use_lovend = plug.lovend_enabled;
        let lovend_boost = (plug.lovend_boost as f32) / 100.0;
        let lovend_out = (plug.lovend_output as f32) / 100.0;
        let use_basiq = plug.basiq_enabled;
        let basiq_level_gain = if use_basiq && plug.basiq_level != 0 {
            10.0f32.powf((plug.basiq_level as f32) / 20.0)
        } else {
            1.0
        };
        let use_wider = plug.wider_enabled && plug.wider_amount > 0;
        let wider_scale = ((plug.wider_amount as f32) / 100.0) * 0.85;
        let wider_haas_delay = if plug.wider_enabled && plug.wider_haas_ms > 0 {
            ((plug.wider_haas_ms as usize) * 48).min(1200)
        } else {
            0
        };
        let use_panip = plug.panip_enabled;
        let panip_mode = PanipulatorMode::from_u8(plug.panip_mode);
        let (panip_gl, panip_gr) = if use_panip && plug.panip_pan != 0 {
            let theta = ((plug.panip_pan as f32 + 100.0) / 200.0) * (PI * 0.5);
            const SQRT2: f32 = core::f32::consts::SQRT_2;
            (theta.cos() * SQRT2, theta.sin() * SQRT2)
        } else {
            (1.0f32, 1.0f32)
        };
        let use_cgate = plug.cgate_enabled;
        let cg_open_thresh = if use_cgate {
            10.0f32.powf((plug.cgate_thresh_db as f32) / 20.0)
        } else {
            0.0
        };
        let cg_close_thresh = cg_open_thresh * 0.631; // -4.0 dB hysteresis prevents chatter
        let cg_floor = if plug.cgate_range_db <= MIN_CLEANGATE_RANGE_DB {
            0.0
        } else {
            10.0f32.powf((plug.cgate_range_db as f32) / 20.0)
        };
        let cg_rel_coeff = 1.0 - (-1.0 / (SAMPLE_RATE * (plug.cgate_release_ms as f32 / 1000.0))).exp();
        let cg_comp_amt = (plug.cgate_comp_pct as f32) / 100.0;
        let use_crystal = plug.crystal_enabled;
        let crystal_amt = (plug.crystal_amount as f32) / 100.0;
        let crystal_deharsh = (plug.crystal_deharsh as f32) / 100.0;
        let mut cg_frame_peak = 0.0f32;
        let mut cg_min_gain = 1.0f32;
        let mut cg_closed_samples = 0usize;

        let use_hpf = dsp.hpf_enabled;
        let use_bass = dsp.eq_bass_db != 0;
        let use_mid = dsp.eq_mid_db != 0;
        let use_treble = dsp.eq_treble_db != 0;
        let use_gate = dsp.gate_db > GATE_OFF_DB;
        let gate_thresh = if use_gate {
            10.0f32.powf((dsp.gate_db as f32) / 20.0)
        } else {
            0.0
        };
        let gate_close_thresh = gate_thresh * 0.72; // ~2.8 dB hysteresis avoids chatter
        let haas_delay = (dsp.haas_ms as usize * 48).min(960);

        let width_scale = (dsp.stereo_width as f32) / 100.0;
        let use_width = dsp.stereo_width != 100;
        let (bal_l, bal_r) = if dsp.balance < 0 {
            (1.0f32, 1.0 + (dsp.balance as f32) / 100.0)
        } else if dsp.balance > 0 {
            (1.0 - (dsp.balance as f32) / 100.0, 1.0f32)
        } else {
            (1.0f32, 1.0f32)
        };
        let use_bal = dsp.balance != 0;

        let ramping = (target_gain - prev_gain).abs() > 1e-4;
        let gain_step = if ramping {
            (target_gain - prev_gain) / (frames.max(1) as f32)
        } else {
            0.0
        };
        let mut g = if ramping { prev_gain } else { target_gain };

        // Gate attack (~3 ms) & release (~120 ms)
        const GATE_ATTACK: f32 = 0.007;
        const GATE_RELEASE: f32 = 0.00018;
        const GATE_HOLD_SAMPLES: u32 = 3840; // 80 ms @ 48 kHz

        // Compressor constants: threshold -18 dBFS (~0.126), ratio 3:1, attack 5 ms, release 80 ms
        const COMP_THRESH: f32 = 0.1259;
        const COMP_ATTACK: f32 = 0.0042;
        const COMP_RELEASE: f32 = 0.00026;
        const COMP_MAKEUP: f32 = 1.4125; // +3.0 dB

        let mut clipped = false;
        let mut gate_closed_samples = 0usize;

        for i in 0..frames {
            let raw_l = src[i * 2];
            let raw_r = src[i * 2 + 1];
            let mut l = if raw_l.is_finite() { raw_l } else { 0.0 };
            let mut r = if raw_r.is_finite() { raw_r } else { 0.0 };

            // 1. High-Pass Filter (80 Hz)
            if use_hpf {
                (l, r) = self.hpf.process(l, r);
            }

            // 2. Stereo-linked Noise Gate
            if use_gate {
                let amp = l.abs().max(r.abs());
                if amp >= gate_thresh {
                    self.gate_hold_samples = GATE_HOLD_SAMPLES;
                    self.gate_gain += (1.0 - self.gate_gain) * GATE_ATTACK;
                } else if self.gate_hold_samples > 0 {
                    if amp >= gate_close_thresh {
                        self.gate_hold_samples = GATE_HOLD_SAMPLES;
                    } else {
                        self.gate_hold_samples -= 1;
                    }
                    self.gate_gain += (1.0 - self.gate_gain) * GATE_ATTACK;
                } else {
                    self.gate_gain *= 1.0 - GATE_RELEASE;
                    if self.gate_gain < 1e-4 {
                        self.gate_gain = 0.0;
                    }
                }
                l *= self.gate_gain;
                r *= self.gate_gain;
                if self.gate_gain < 0.05 {
                    gate_closed_samples += 1;
                }
            } else {
                self.gate_gain = 1.0;
            }

            // 3. 3-Band EQ
            if use_bass {
                (l, r) = self.eq_low.process(l, r);
            }
            if use_mid {
                (l, r) = self.eq_mid.process(l, r);
            }
            if use_treble {
                (l, r) = self.eq_high.process(l, r);
            }

            // 4. Haas Mono-to-Stereo Widener (delays R via lock-free ring buffer)
            if haas_delay > 0 {
                self.haas_buf[self.haas_pos] = r;
                let read_pos = (self.haas_pos + 1024 - haas_delay) & 1023;
                let delayed_r = self.haas_buf[read_pos];
                self.haas_pos = (self.haas_pos + 1) & 1023;
                // Gentle 80/20 blend keeps phase natural while adding clear stereo spread.
                r = delayed_r * 0.85 + r * 0.15;
            }

            // 5. Swap L/R, Balance, Mid/Side Width
            if dsp.swap_lr {
                core::mem::swap(&mut l, &mut r);
            }
            if use_width {
                let mid = 0.5 * (l + r);
                let side = 0.5 * (l - r) * width_scale;
                l = mid + side;
                r = mid - side;
            }
            if use_bal {
                l *= bal_l;
                r *= bal_r;
            }

            // 5b. Built-In Studio VST Plugin Rack:
            //     CleanGate -> PitchProof -> LoVend -> BasiQ -> Crystal -> Wider (+Haas) -> Panipulator
            if use_cgate {
                if plug.cgate_hpf {
                    (l, r) = self.cgate_hpf.process(l, r);
                }
                let amp = l.abs().max(r.abs());
                if amp > cg_frame_peak {
                    cg_frame_peak = amp;
                }
                // Bit-transparent 1.0 open gain + 4 dB hysteresis + 40 ms hold + smooth release to Range floor
                const CG_ATTACK: f32 = 0.0104; // ~2 ms smooth zero-click attack
                const CG_HOLD_SAMPLES: u32 = 1920; // 40 ms @ 48 kHz
                if amp >= cg_open_thresh {
                    self.cgate_hold = CG_HOLD_SAMPLES;
                    self.cgate_gain += (1.0 - self.cgate_gain) * CG_ATTACK;
                } else if self.cgate_hold > 0 {
                    if amp >= cg_close_thresh {
                        self.cgate_hold = CG_HOLD_SAMPLES;
                    } else {
                        self.cgate_hold -= 1;
                    }
                    self.cgate_gain += (1.0 - self.cgate_gain) * CG_ATTACK;
                } else {
                    self.cgate_gain += (cg_floor - self.cgate_gain) * cg_rel_coeff;
                    if cg_floor == 0.0 && self.cgate_gain < 1e-4 {
                        self.cgate_gain = 0.0;
                    }
                }
                if !self.cgate_gain.is_finite() {
                    self.cgate_gain = 1.0;
                }
                if self.cgate_gain < 0.35 {
                    cg_closed_samples += 1;
                }
                let mut total_gr = self.cgate_gain;
                l *= self.cgate_gain;
                r *= self.cgate_gain;

                // Transparent soft-knee vocal opto-compressor (only when Comp knob > 0%)
                if cg_comp_amt > 0.005 {
                    let pk = l.abs().max(r.abs());
                    if !self.cgate_comp_env.is_finite() {
                        self.cgate_comp_env = 0.0;
                    }
                    let c_coeff = if pk > self.cgate_comp_env { 0.0026 } else { 0.00019 };
                    self.cgate_comp_env += (pk - self.cgate_comp_env) * c_coeff;
                    let thresh = 0.25 - 0.16 * cg_comp_amt; // -12 dBFS down to -21 dBFS
                    let ratio = 1.5 + 3.0 * cg_comp_amt; // 1.5:1 up to 4.5:1
                    let makeup = 1.0 + 0.55 * cg_comp_amt;
                    let gr = if self.cgate_comp_env > thresh {
                        (thresh / self.cgate_comp_env).powf(1.0 - 1.0 / ratio)
                    } else {
                        1.0
                    };
                    total_gr *= gr;
                    l *= gr * makeup;
                    r *= gr * makeup;
                }
                if total_gr < cg_min_gain {
                    cg_min_gain = total_gr;
                }
            } else {
                self.cgate_gain = 1.0;
            }

            if use_pitch {
                let wp = self.pitch_write_pos;
                self.pitch_buf_l[wp] = l;
                self.pitch_buf_r[wp] = r;

                let ph_a = self.pitch_phase;
                let ph_b = (ph_a + 0.5).fract();
                let wa = 0.5 * (1.0 - (2.0 * PI * ph_a).cos());
                let wb = 1.0 - wa;

                let da = ph_a * 1024.0;
                let db = ph_b * 1024.0;
                let (pl_a, pr_a) = pitch_read_frac(&self.pitch_buf_l, &self.pitch_buf_r, wp, da);
                let (pl_b, pr_b) = pitch_read_frac(&self.pitch_buf_l, &self.pitch_buf_r, wp, db);
                let wet_l = pl_a * wa + pl_b * wb;
                let wet_r = pr_a * wa + pr_b * wb;
                l = l + (wet_l - l) * pitch_wet;
                r = r + (wet_r - r) * pitch_wet;

                self.pitch_write_pos = (wp + 1) & 1023;
                self.pitch_phase = (self.pitch_phase + pitch_phase_inc).rem_euclid(1.0);
            }

            if use_lovend {
                let (cl, cr) = self.lovend_hpf.process(l, r);
                let (bl, br) = self.lovend_bp.process(cl, cr);
                // Warm asymmetric harmonic saturation in the selected bass band
                let drv = 1.0 + 3.2 * lovend_boost;
                let hl = (bl * drv + 0.24 * bl * bl).tanh();
                let hr = (br * drv + 0.24 * br * br).tanh();
                let add = lovend_boost * 1.45;
                l = (cl + hl * add) * lovend_out;
                r = (cr + hr * add) * lovend_out;
            }

            if use_basiq {
                if plug.basiq_low != 0 {
                    (l, r) = self.basiq_lo.process(l, r);
                }
                if plug.basiq_mid != 0 {
                    (l, r) = self.basiq_mi.process(l, r);
                }
                if plug.basiq_high != 0 {
                    (l, r) = self.basiq_hi.process(l, r);
                }
                if plug.basiq_level != 0 {
                    l *= basiq_level_gain;
                    r *= basiq_level_gain;
                }
            }

            if use_crystal {
                if plug.crystal_hpf {
                    (l, r) = self.crystal_hpf.process(l, r);
                }
                if crystal_amt > 0.005 {
                    // DOTEC-AUDIO DeeCrystal-style clean air shelf + silky even-order harmonic sheen
                    // + dynamic 7.5 kHz sibilance de-harsher so vocals stay glassy, never piercing.
                    let (sh_l, sh_r) = self.crystal_shelf.process(l, r);
                    let (hi_l, hi_r) = self.crystal_split_hp.process(l, r);
                    let exc_l_raw = (hi_l * 1.45).tanh() + 0.22 * hi_l * hi_l.abs();
                    let exc_r_raw = (hi_r * 1.45).tanh() + 0.22 * hi_r * hi_r.abs();
                    self.crystal_dc_l += (exc_l_raw - self.crystal_dc_l) * 0.001;
                    self.crystal_dc_r += (exc_r_raw - self.crystal_dc_r) * 0.001;
                    if !self.crystal_dc_l.is_finite() { self.crystal_dc_l = 0.0; }
                    if !self.crystal_dc_r.is_finite() { self.crystal_dc_r = 0.0; }
                    let (sp_l, sp_r) = self.crystal_sheen_hp.process(
                        exc_l_raw - self.crystal_dc_l,
                        exc_r_raw - self.crystal_dc_r,
                    );
                    let (sib_l, sib_r) = self.crystal_sib_bp.process(sh_l, sh_r);
                    let sib_pk = sib_l.abs().max(sib_r.abs());
                    if !self.crystal_sib_env.is_finite() {
                        self.crystal_sib_env = 0.0;
                    }
                    let sc = if sib_pk > self.crystal_sib_env { 0.025 } else { 0.0008 };
                    self.crystal_sib_env += (sib_pk - self.crystal_sib_env) * sc;
                    let tame = if crystal_deharsh > 0.01 && self.crystal_sib_env > 0.16 {
                        let over = ((self.crystal_sib_env - 0.16) / 0.16).min(3.0);
                        (1.0 - 0.68 * crystal_deharsh * (over / (1.0 + over))).clamp(0.25, 1.0)
                    } else {
                        1.0
                    };
                    let sheen_mix = 0.32 * crystal_amt * tame;
                    let shelf_mix = tame;
                    l = l + (sh_l - l) * shelf_mix + sp_l * sheen_mix;
                    r = r + (sh_r - r) * shelf_mix + sp_r * sheen_mix;
                }
            }

            if use_wider {
                // Phase-safe 100% mono-compatible widener: +diff on L, -diff on R cancels identically in L+R
                let mono = 0.5 * (l + r);
                let (a1, _) = self.wider_ap1.process(mono, 0.0);
                let (a2, _) = self.wider_ap2.process(a1, 0.0);
                let (a3, _) = self.wider_ap3.process(a2, 0.0);
                let wp = self.wider_comb_pos;
                let delayed = self.wider_comb[(wp + 128 - 67) & 127];
                self.wider_comb[wp] = mono;
                self.wider_comb_pos = (wp + 1) & 127;
                let diff = (a3 - mono) * 0.55 + (mono - delayed) * 0.45;
                l += diff * wider_scale;
                r -= diff * wider_scale;
            }
            if wider_haas_delay > 0 {
                // Integrated Haas psychoacoustic stereo delay inside Wider (0..25 ms @ 48 kHz)
                self.wider_haas_buf[self.wider_haas_pos] = r;
                let rp = (self.wider_haas_pos + 2048 - wider_haas_delay) & 2047;
                let delayed_r = self.wider_haas_buf[rp];
                self.wider_haas_pos = (self.wider_haas_pos + 1) & 2047;
                r = delayed_r * 0.85 + r * 0.15;
            }

            if use_panip {
                (l, r) = match panip_mode {
                    PanipulatorMode::Stereo => (l, r),
                    PanipulatorMode::Mono => {
                        let m = 0.5 * (l + r);
                        (m, m)
                    }
                    PanipulatorMode::Swap => (r, l),
                    PanipulatorMode::Left => (l, 0.0),
                    PanipulatorMode::Right => (0.0, r),
                    PanipulatorMode::Side => {
                        let s = 0.5 * (l - r);
                        (s, -s)
                    }
                };
                if plug.panip_flip_l {
                    l = -l;
                }
                if plug.panip_flip_r {
                    r = -r;
                }
                if plug.panip_pan != 0 {
                    l *= panip_gl;
                    r *= panip_gr;
                }
            }

            // 6. Smooth Stereo-Linked 3:1 Voice Compressor
            if dsp.compressor {
                let peak = l.abs().max(r.abs());
                if !self.comp_env.is_finite() {
                    self.comp_env = 0.0;
                }
                let coeff = if peak > self.comp_env {
                    COMP_ATTACK
                } else {
                    COMP_RELEASE
                };
                self.comp_env += (peak - self.comp_env) * coeff;
                let comp_gain = if self.comp_env > COMP_THRESH {
                    // 3:1 ratio: gain_out = thresh * (env/thresh)^(1/3) / env = (thresh/env)^(2/3)
                    (COMP_THRESH / self.comp_env).powf(0.6667) * COMP_MAKEUP
                } else {
                    COMP_MAKEUP
                };
                l *= comp_gain;
                r *= comp_gain;
            }

            // 6b. LoudMic Engine (Tight 110Hz HPF + 3.2kHz Presence · 3-Band OTT · Mid Punch · Tube Saturator · Brickwall Maximizer)
            if use_loud_pres {
                (l, r) = self.loud_hpf.process(l, r);
                if loud.presence_db > 0 {
                    (l, r) = self.loud_presence_eq.process(l, r);
                }
            }
            if use_loud_ott {
                let (lo_l, lo_r) = self.loud_ott_lp.process(l, r);
                let (hi_l, hi_r) = self.loud_ott_hp.process(l, r);
                let mid_l = l - lo_l - hi_l;
                let mid_r = r - lo_r - hi_r;

                let g_lo = ott_band_gain(lo_l.abs().max(lo_r.abs()), &mut self.ott_env_low, 0.08, 0.004);
                let g_mid = ott_band_gain(mid_l.abs().max(mid_r.abs()), &mut self.ott_env_mid, 0.07, 0.003);
                let g_hi = ott_band_gain(hi_l.abs().max(hi_r.abs()), &mut self.ott_env_high, 0.05, 0.0025);

                let wet_l = lo_l * g_lo + mid_l * g_mid + hi_l * g_hi;
                let wet_r = lo_r * g_lo + mid_r * g_mid + hi_r * g_hi;
                l = l + (wet_l - l) * ott_wet;
                r = r + (wet_r - r) * ott_wet;
            }
            if use_loud_mid {
                let m = 0.5 * (l + r) * loud_mid_gain;
                let s = 0.5 * (l - r);
                l = m + s;
                r = m - s;
            }
            if use_loud_sat {
                // Asymmetric soft-tube waveshaper + 1-pole DC blocker (dense 2nd/3rd harmonics)
                let sl_raw = (l * sat_drive + 0.16 * sat_wet * l * l).tanh();
                let sr_raw = (r * sat_drive + 0.16 * sat_wet * r * r).tanh();
                self.sat_dc_l += (sl_raw - self.sat_dc_l) * 0.0005;
                self.sat_dc_r += (sr_raw - self.sat_dc_r) * 0.0005;
                if !self.sat_dc_l.is_finite() { self.sat_dc_l = 0.0; }
                if !self.sat_dc_r.is_finite() { self.sat_dc_r = 0.0; }
                let sl = sl_raw - self.sat_dc_l;
                let sr = sr_raw - self.sat_dc_r;
                l = l + (sl - l) * sat_wet;
                r = r + (sr - r) * sat_wet;
            }
            if use_loud_max {
                // Fast-attack brickwall maximizer + noise-floor-guarded upward lift
                let peak = l.abs().max(r.abs());
                if !self.max_env.is_finite() {
                    self.max_env = 0.0;
                }
                let coeff = if peak > self.max_env { 0.065 } else { 0.00046 };
                self.max_env += (peak - self.max_env) * coeff;
                let env = self.max_env;
                let up_lift = if env > 0.005 && env < 0.18 {
                    // Upward lift on quiet speech above -46 dBFS noise floor (leaves silence clean)
                    let target = (0.18 / env).powf(0.42 * max_amt).min(1.0 + 2.5 * max_amt);
                    target
                } else {
                    1.0
                };
                let driven = env * max_pre_gain * up_lift;
                let max_gain = if driven > 0.88 {
                    (0.88 + (driven - 0.88) * 0.08) / env.max(1e-6)
                } else {
                    max_pre_gain * up_lift
                };
                l *= max_gain;
                r *= max_gain;
            }
            if use_ear_focus {
                // Psychoacoustic 2–5 kHz Overtalk Concentrator + Anti-Fizz:
                // Dual 220 Hz HPF -> +10 dB resonant 3.3 kHz ear peak -> 6.8 kHz anti-fizz LPF
                let (el1, er1) = self.ear_hpf1.process(l, r);
                let (el2, er2) = self.ear_hpf2.process(el1, er1);
                let (el3, er3) = self.ear_peak.process(el2, er2);
                let (el4, er4) = self.ear_lpf.process(el3, er3);
                l = l + (el4 - l) * ear_wet;
                r = r + (er4 - r) * ear_wet;
            }

            // 7. Smooth dB Gain Booster + Limiter / Hard Clip
            g += gain_step;
            l *= g;
            r *= g;

            if dsp.hard_clip {
                if !l.is_finite() {
                    l = 0.0;
                } else if l.abs() > 1.0 {
                    l = l.clamp(-1.0, 1.0);
                    clipped = true;
                }
                if !r.is_finite() {
                    r = 0.0;
                } else if r.abs() > 1.0 {
                    r = r.clamp(-1.0, 1.0);
                    clipped = true;
                }
            } else {
                let (sl, cl) = soft_limit(l);
                let (sr, cr) = soft_limit(r);
                l = sl;
                r = sr;
                if cl || cr {
                    clipped = true;
                }
            }

            // 8. Unclamped Opus Float Gate Booster (1x / 2x / 5x / 10x)
            //    Drives raw float PCM above ±1.0 directly into libopus CELT (matching module
            //    dc_reject/hp_cutoff gain patches) with a wide ±64.0 safety rail against NaN/Inf.
            if dsp.gate_boost_x > 1 {
                let mult = dsp.gate_boost_x as f32;
                l = (l * mult).clamp(-64.0, 64.0);
                r = (r * mult).clamp(-64.0, 64.0);
                if l.abs() > 1.0 || r.abs() > 1.0 {
                    clipped = true;
                }
            }

            dst[i * 2] = l;
            dst[i * 2 + 1] = r;
        }

        if use_cgate {
            let gr_db = if cg_min_gain < 0.999 {
                (-20.0 * cg_min_gain.max(1e-4).log10()).clamp(0.0, 80.0)
            } else {
                0.0
            };
            CLEANGATE_OPEN.store(cg_closed_samples <= frames / 2, Ordering::Relaxed);
            CLEANGATE_GR_X10.store((gr_db * 10.0) as u32, Ordering::Relaxed);
            CLEANGATE_IN_X1000.store((cg_frame_peak.min(1.0) * 1000.0) as u32, Ordering::Relaxed);
        } else {
            CLEANGATE_OPEN.store(true, Ordering::Relaxed);
            CLEANGATE_GR_X10.store(0, Ordering::Relaxed);
        }

        FrameProcessResult {
            clipped,
            gate_closed: (use_gate && gate_closed_samples > frames / 2)
                || (use_cgate && cg_closed_samples > frames / 2),
        }
    }
}

#[inline]
fn pitch_read_frac(buf_l: &[f32; 1024], buf_r: &[f32; 1024], write_pos: usize, delay: f32) -> (f32, f32) {
    let d_int = delay.floor() as usize;
    let frac = delay - (d_int as f32);
    let i0 = (write_pos + 1024 - (d_int & 1023)) & 1023;
    let i1 = (i0 + 1023) & 1023;
    let l = buf_l[i0] + (buf_l[i1] - buf_l[i0]) * frac;
    let r = buf_r[i0] + (buf_r[i1] - buf_r[i0]) * frac;
    (l, r)
}

#[inline]
fn ott_band_gain(peak: f32, env: &mut f32, thresh_hi: f32, noise_floor: f32) -> f32 {
    if !env.is_finite() {
        *env = 0.0;
    }
    let coeff = if peak > *env { 0.015 } else { 0.00055 };
    *env += (peak - *env) * coeff;
    let e = *env;
    if e < noise_floor {
        1.0
    } else if e > thresh_hi {
        // Downward 6:1 compression above threshold + makeup
        ((thresh_hi / e).powf(0.8333) * 1.45).clamp(0.18, 2.6)
    } else {
        // Upward lift on quiet band energy above noise floor
        ((thresh_hi / e).powf(0.32) * 1.15).clamp(1.0, 2.8)
    }
}

#[inline]
pub fn soft_limit(v: f32) -> (f32, bool) {
    if !v.is_finite() {
        return (0.0, false);
    }
    let a = v.abs();
    if a <= 0.985 {
        (v, false)
    } else {
        (
            v.signum() * (0.985 + 0.015 * ((a - 0.985) / 0.015).tanh()),
            true,
        )
    }
}

/// Computes `(peak_l, peak_r, peak_diff, correlation)` on interleaved 2ch PCM.
/// `correlation` is in `[-1.0, +1.0]` (`+1.0` = identical mono, `0.0` = decorrelated stereo, `-1.0` = inverted).
#[inline]
pub fn stereo_metrics_full(interleaved: &[f32]) -> (f32, f32, f32, f32) {
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;
    let mut peak_diff = 0.0f32;
    let mut sum_lr = 0.0f64;
    let mut sum_ll = 0.0f64;
    let mut sum_rr = 0.0f64;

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
        let ld = l as f64;
        let rd = r as f64;
        sum_lr += ld * rd;
        sum_ll += ld * ld;
        sum_rr += rd * rd;
    }

    let denom = (sum_ll * sum_rr).sqrt();
    let corr = if denom > 1e-12 {
        (sum_lr / denom).clamp(-1.0, 1.0) as f32
    } else {
        0.0
    };

    (peak_l, peak_r, peak_diff, corr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_dsp_pack_unpack_round_trip() {
        let mut cfg = StereoConfig::default();
        cfg.stereo_width = 165;
        cfg.balance = -40;
        cfg.haas_ms = 12;
        cfg.eq_bass_db = 7;
        cfg.eq_mid_db = -5;
        cfg.eq_treble_db = 9;
        cfg.gate_db = -34;
        cfg.swap_lr = true;
        cfg.hpf_enabled = true;
        cfg.compressor = true;
        cfg.hard_clip = true;
        cfg.gate_boost_x = 10;

        let packed = HotDspConfig::pack(&cfg);
        let u = HotDspConfig::unpack(packed);
        assert_eq!(u.stereo_width, 165);
        assert_eq!(u.balance, -40);
        assert_eq!(u.haas_ms, 12);
        assert_eq!(u.eq_bass_db, 7);
        assert_eq!(u.eq_mid_db, -5);
        assert_eq!(u.eq_treble_db, 9);
        assert_eq!(u.gate_db, -34);
        assert!(u.swap_lr && u.hpf_enabled && u.compressor && u.hard_clip);
        assert_eq!(u.gate_boost_x, 10);
    }

    static DSP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn gate_boost_drives_unclamped_opus_floats() {
        let _guard = DSP_TEST_LOCK.lock().unwrap();
        HotLoudMicConfig::store_from(&StereoConfig::default());
        HotPluginsConfig::store_from(&StereoConfig::default());
        let mut state = DspState::new();
        let src = [0.5f32, -0.4, 0.25, -0.25];
        let mut dst = [0.0f32; 4];
        let mut dsp = HotDspConfig::default_passthrough();
        dsp.gate_boost_x = 10;
        let res = state.process_frame(&src, &mut dst, 2, &dsp, 1.0, 1.0);
        assert!(res.clipped);
        assert!((dst[0] - 5.0).abs() < 1e-4);
        assert!((dst[1] - (-4.0)).abs() < 1e-4);
        assert!((dst[2] - 2.5).abs() < 1e-4);
        assert!((dst[3] - (-2.5)).abs() < 1e-4);
    }

    #[test]
    fn loudmic_pack_unpack_and_boosts_quiet_voice() {
        let _guard = DSP_TEST_LOCK.lock().unwrap();
        HotPluginsConfig::store_from(&StereoConfig::default());
        let mut cfg = StereoConfig::default();
        cfg.loudmic_enabled = true;
        cfg.loud_maximizer = true;
        cfg.loud_max_amount = 85;
        cfg.loud_ott = true;
        cfg.loud_ott_amount = 75;
        cfg.loud_presence = true;
        cfg.loud_presence_db = 8;
        cfg.loud_saturator = true;
        cfg.loud_sat_drive = 60;
        cfg.loud_mid_boost = true;
        cfg.loud_mid_boost_db = 4;
        cfg.loud_raw_apm = true;
        HotLoudMicConfig::store_from(&cfg);
        let u = HotLoudMicConfig::load();
        assert!(u.enabled && u.maximizer && u.ott && u.presence && u.saturator && u.mid_boost && u.raw_apm);
        assert_eq!(u.max_amount, 85);
        assert_eq!(u.ott_amount, 75);
        assert_eq!(u.presence_db, 8);
        assert_eq!(u.sat_drive, 60);
        assert_eq!(u.mid_boost_db, 4);

        let mut state = DspState::new();
        let dsp = HotDspConfig::default_passthrough();
        // Feed 160 samples of quiet 1 kHz voice (~0.06 peak) and verify LoudMic lifts RMS cleanly
        let mut src = [0.0f32; 320];
        let mut dst = [0.0f32; 320];
        for i in 0..160 {
            let v = 0.06 * (2.0 * PI * 1000.0 * (i as f32) / SAMPLE_RATE).sin();
            src[i * 2] = v;
            src[i * 2 + 1] = v;
        }
        state.process_frame(&src, &mut dst, 160, &dsp, 1.0, 1.0);
        assert!(dst.iter().all(|s| s.is_finite()));
        let out_peak = dst[200..].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(out_peak > 0.20, "expected LoudMic to lift quiet 0.06 signal, got {out_peak}");

        // Restore off state so sibling unit tests stay deterministic
        HotLoudMicConfig::store_from(&StereoConfig::default());
    }

    #[test]
    fn width_zero_collapses_to_mono_and_swap_swaps() {
        let _guard = DSP_TEST_LOCK.lock().unwrap();
        HotLoudMicConfig::store_from(&StereoConfig::default());
        HotPluginsConfig::store_from(&StereoConfig::default());
        let mut state = DspState::new();
        let src = [0.6f32, -0.2, 0.4, 0.0, 0.2, 0.8, -0.5, 0.5];
        let mut dst = [0.0f32; 8];

        let mut dsp = HotDspConfig::default_passthrough();
        dsp.stereo_width = 0;
        state.process_frame(&src, &mut dst, 4, &dsp, 1.0, 1.0);
        for i in 0..4 {
            assert!((dst[i * 2] - dst[i * 2 + 1]).abs() < 1e-6);
        }

        let mut dsp_swap = HotDspConfig::default_passthrough();
        dsp_swap.swap_lr = true;
        state.process_frame(&src, &mut dst, 4, &dsp_swap, 1.0, 1.0);
        assert!((dst[0] - (-0.2)).abs() < 1e-6);
        assert!((dst[1] - 0.6).abs() < 1e-6);
    }

    #[test]
    fn correlation_detects_mono_vs_inverted_vs_stereo() {
        let mono = [0.5f32, 0.5, -0.4, -0.4, 0.3, 0.3, -0.2, -0.2];
        let (_, _, _, c_mono) = stereo_metrics_full(&mono);
        assert!(c_mono > 0.99);

        let inv = [0.5f32, -0.5, -0.4, 0.4, 0.3, -0.3, -0.2, 0.2];
        let (_, _, _, c_inv) = stereo_metrics_full(&inv);
        assert!(c_inv < -0.99);

        let stereo = [0.5f32, 0.0, 0.0, 0.5, -0.5, 0.0, 0.0, -0.5];
        let (_, _, _, c_st) = stereo_metrics_full(&stereo);
        assert!(c_st.abs() < 0.05);
    }

    #[test]
    fn nan_samples_do_not_poison_dsp_and_all_min_config_packs_nonzero() {
        let _guard = DSP_TEST_LOCK.lock().unwrap();
        HotLoudMicConfig::store_from(&StereoConfig::default());
        HotPluginsConfig::store_from(&StereoConfig::default());
        let mut cfg = StereoConfig::default();
        cfg.stereo_width = 0;
        cfg.balance = -100;
        cfg.haas_ms = 0;
        cfg.eq_bass_db = MIN_EQ_DB;
        cfg.eq_mid_db = MIN_EQ_DB;
        cfg.eq_treble_db = MIN_EQ_DB;
        cfg.gate_db = GATE_OFF_DB;
        cfg.swap_lr = false;
        cfg.hpf_enabled = false;
        cfg.compressor = false;
        cfg.hard_clip = false;
        let packed = HotDspConfig::pack(&cfg);
        assert_ne!(packed, 0);
        let unpacked = HotDspConfig::unpack(packed);
        assert_eq!(unpacked.stereo_width, 0);
        assert_eq!(unpacked.balance, -100);
        assert_eq!(unpacked.eq_bass_db, MIN_EQ_DB);

        let mut state = DspState::new();
        let mut dsp = HotDspConfig::default_passthrough();
        dsp.hpf_enabled = true;
        dsp.eq_bass_db = 6;
        dsp.compressor = true;
        let bad_src = [f32::NAN, f32::INFINITY, 0.3, -0.3, 0.25, -0.25, 0.2, -0.2];
        let mut dst = [0.0f32; 8];
        state.process_frame(&bad_src, &mut dst, 4, &dsp, 1.0, 1.0);
        assert!(dst.iter().all(|s| s.is_finite()));
        assert!(dst[2].abs() > 0.05 && dst[3].abs() > 0.05);
    }

    #[test]
    fn builtin_plugins_pack_unpack_and_process_cleanly() {
        let _guard = DSP_TEST_LOCK.lock().unwrap();
        HotLoudMicConfig::store_from(&StereoConfig::default());

        let mut cfg = StereoConfig::default();
        cfg.basiq_enabled = true;
        cfg.basiq_low = -4;
        cfg.basiq_mid = 8;
        cfg.basiq_high = 5;
        cfg.basiq_level = 3;
        cfg.lovend_enabled = true;
        cfg.lovend_boost = 75;
        cfg.lovend_freq_hz = 80;
        cfg.lovend_output = 110;
        cfg.wider_enabled = true;
        cfg.wider_amount = 150;
        cfg.wider_haas_ms = 12;
        cfg.panip_enabled = true;
        cfg.panip_mode = PanipulatorMode::Stereo as u8;
        cfg.panip_flip_l = true;
        cfg.panip_flip_r = false;
        cfg.panip_pan = -35;
        cfg.pitch_enabled = true;
        cfg.pitch_semitones = 5;
        cfg.pitch_blend = 70;
        cfg.pitch_detune_cents = -15;
        cfg.cgate_enabled = true;
        cfg.cgate_thresh_db = -38;
        cfg.cgate_range_db = -50;
        cfg.cgate_release_ms = 160;
        cfg.cgate_comp_pct = 45;
        cfg.cgate_hpf = true;
        cfg.crystal_enabled = true;
        cfg.crystal_amount = 65;
        cfg.crystal_freq_khz = 8;
        cfg.crystal_deharsh = 50;
        cfg.crystal_hpf = true;

        let (a, b, c) = HotPluginsConfig::pack(&cfg);
        let u = HotPluginsConfig::unpack(a, b, c);
        assert!(u.basiq_enabled && u.basiq_low == -4 && u.basiq_mid == 8 && u.basiq_high == 5 && u.basiq_level == 3);
        assert!(u.lovend_enabled && u.lovend_boost == 75 && u.lovend_freq_hz == 80 && u.lovend_output == 110);
        assert!(u.wider_enabled && u.wider_amount == 150 && u.wider_haas_ms == 12);
        assert!(u.panip_enabled && u.panip_flip_l && !u.panip_flip_r && u.panip_pan == -35);
        assert!(u.pitch_enabled && u.pitch_semitones == 5 && u.pitch_blend == 70 && u.pitch_detune_cents == -15);
        assert!(u.cgate_enabled && u.cgate_thresh_db == -38 && u.cgate_range_db == -50 && u.cgate_release_ms == 160 && u.cgate_comp_pct == 45 && u.cgate_hpf);
        assert!(u.crystal_enabled && u.crystal_amount == 65 && u.crystal_freq_khz == 8 && u.crystal_deharsh == 50 && u.crystal_hpf);

        // Verify CleanGate is bit-transparent above threshold and cleanly attenuates quiet noise below threshold
        let mut cg_cfg = StereoConfig::default();
        cg_cfg.cgate_enabled = true;
        cg_cfg.cgate_thresh_db = -30; // ~0.0316
        cg_cfg.cgate_range_db = -80;  // full mute
        cg_cfg.cgate_release_ms = 20;
        cg_cfg.cgate_comp_pct = 0;
        cg_cfg.cgate_hpf = false;
        HotPluginsConfig::store_from(&cg_cfg);
        let mut st_cg = DspState::new();
        let dsp = HotDspConfig::default_passthrough();
        let mut quiet = [0.002f32; 512]; // -54 dBFS background hiss
        let mut out_q = [0.0f32; 512];
        for _ in 0..20 {
            st_cg.process_frame(&quiet, &mut out_q, 256, &dsp, 1.0, 1.0);
        }
        assert!(out_q[510].abs() < 0.0005, "CleanGate did not attenuate noise: {}", out_q[510]);
        quiet.fill(0.25); // loud voice above -30 dBFS
        for _ in 0..6 {
            st_cg.process_frame(&quiet, &mut out_q, 256, &dsp, 1.0, 1.0);
        }
        assert!((out_q[510] - 0.25).abs() < 0.01, "CleanGate colored open voice: {}", out_q[510]);

        // Verify Crystal lifts high-frequency air cleanly
        let mut cr_cfg = StereoConfig::default();
        cr_cfg.crystal_enabled = true;
        cr_cfg.crystal_amount = 80;
        cr_cfg.crystal_freq_khz = 6;
        cr_cfg.crystal_deharsh = 40;
        HotPluginsConfig::store_from(&cr_cfg);
        let mut st_cr = DspState::new();
        let mut hi_in = [0.0f32; 512];
        let mut hi_out = [0.0f32; 512];
        for i in 0..256 {
            let v = 0.08 * (2.0 * PI * 8000.0 * (i as f32) / SAMPLE_RATE).sin();
            hi_in[i * 2] = v;
            hi_in[i * 2 + 1] = v;
        }
        st_cr.process_frame(&hi_in, &mut hi_out, 256, &dsp, 1.0, 1.0);
        let pk_hi = hi_out[200..].iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(pk_hi > 0.12 && hi_out.iter().all(|x| x.is_finite()), "Crystal did not lift 8kHz air: {pk_hi}");

        // Verify Wider is 100% mono-compatible when Haas == 0
        let mut wider_cfg = StereoConfig::default();
        wider_cfg.wider_enabled = true;
        wider_cfg.wider_amount = 150;
        wider_cfg.wider_haas_ms = 0;
        HotPluginsConfig::store_from(&wider_cfg);
        let mut st = DspState::new();
        let mut src = [0.0f32; 512];
        let mut dst = [0.0f32; 512];
        for i in 0..256 {
            let v = 0.25 * (2.0 * PI * 900.0 * (i as f32) / SAMPLE_RATE).sin();
            src[i * 2] = v;
            src[i * 2 + 1] = v;
        }
        st.process_frame(&src, &mut dst, 256, &dsp, 1.0, 1.0);
        let mut max_mono_err = 0.0f32;
        let mut max_side = 0.0f32;
        for i in 80..256 {
            let mono_in = 0.5 * (src[i * 2] + src[i * 2 + 1]);
            let mono_out = 0.5 * (dst[i * 2] + dst[i * 2 + 1]);
            max_mono_err = max_mono_err.max((mono_in - mono_out).abs());
            max_side = max_side.max((dst[i * 2] - dst[i * 2 + 1]).abs());
        }
        assert!(max_mono_err < 1e-4, "Wider broke mono sum: err={max_mono_err}");
        assert!(max_side > 0.05, "Wider did not generate stereo width: side={max_side}");

        // Verify Panipulator Left-channel polarity flip inverts L and preserves R
        let mut pan_cfg = StereoConfig::default();
        pan_cfg.panip_enabled = true;
        pan_cfg.panip_flip_l = true;
        HotPluginsConfig::store_from(&pan_cfg);
        let mut st2 = DspState::new();
        let s4 = [0.3f32, 0.4, -0.2, 0.5];
        let mut d4 = [0.0f32; 4];
        st2.process_frame(&s4, &mut d4, 2, &dsp, 1.0, 1.0);
        assert!((d4[0] - (-0.3)).abs() < 1e-5 && (d4[1] - 0.4).abs() < 1e-5);

        // Verify Panipulator Left Only isolates L (mutes R) and Right Only isolates R (mutes L)
        pan_cfg.panip_flip_l = false;
        pan_cfg.panip_mode = PanipulatorMode::Left as u8;
        HotPluginsConfig::store_from(&pan_cfg);
        st2.process_frame(&s4, &mut d4, 2, &dsp, 1.0, 1.0);
        assert!((d4[0] - 0.3).abs() < 1e-5 && d4[1].abs() < 1e-6);

        pan_cfg.panip_mode = PanipulatorMode::Right as u8;
        HotPluginsConfig::store_from(&pan_cfg);
        st2.process_frame(&s4, &mut d4, 2, &dsp, 1.0, 1.0);
        assert!(d4[0].abs() < 1e-6 && (d4[1] - 0.4).abs() < 1e-5);

        // Verify all 5 plugins + Ear Focus active simultaneously stay finite & non-silent
        cfg.loudmic_enabled = true;
        cfg.loud_ear_focus = true;
        cfg.loud_ear_focus_amt = 85;
        HotLoudMicConfig::store_from(&cfg);
        HotPluginsConfig::store_from(&cfg);
        let mut st3 = DspState::new();
        st3.process_frame(&src, &mut dst, 256, &dsp, 1.0, 1.0);
        assert!(dst.iter().all(|s| s.is_finite()));
        assert!(dst[200..].iter().any(|s| s.abs() > 0.05));

        HotLoudMicConfig::store_from(&StereoConfig::default());
        HotPluginsConfig::store_from(&StereoConfig::default());
    }
}
