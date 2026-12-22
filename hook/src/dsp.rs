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
use core::sync::atomic::{AtomicU64, Ordering};

use phoenix_stereo_shared::{StereoConfig, GATE_OFF_DB, MAX_EQ_DB, MAX_HAAS_MS, MIN_EQ_DB};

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
            haas_buf: [0.0; 1024],
            haas_pos: 0,
        }
    }

    fn sync_filters(&mut self, dsp: &HotDspConfig) {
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
        self.sync_filters(dsp);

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

            dst[i * 2] = l;
            dst[i * 2 + 1] = r;
        }

        FrameProcessResult {
            clipped,
            gate_closed: use_gate && gate_closed_samples > frames / 2,
        }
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
    }

    #[test]
    fn width_zero_collapses_to_mono_and_swap_swaps() {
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
}
