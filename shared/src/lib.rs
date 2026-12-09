//! Shared configuration, Opus ctl constants, AOB signatures, and GitHub update checker for Discord Phoenix Stereo.

pub mod updater;

/// Standard libopus 1.5.2 encoder CTL request IDs (verified in discord_media.exe).
pub mod opus {
    pub const OPUS_SET_BITRATE: i32 = 4002;       // 0xFA2
    pub const OPUS_SET_MAX_BANDWIDTH: i32 = 4004; // 0xFA4
    pub const OPUS_SET_VBR: i32 = 4006;           // 0xFA6
    pub const OPUS_SET_BANDWIDTH: i32 = 4008;     // 0xFA8
    pub const OPUS_SET_COMPLEXITY: i32 = 4010;    // 0xFAA
    pub const OPUS_SET_INBAND_FEC: i32 = 4012;    // 0xFAC
    pub const OPUS_SET_DTX: i32 = 4016;           // 0xFB0
    pub const OPUS_SET_FORCE_CHANNELS: i32 = 4022;// 0xFB6
    pub const OPUS_SET_SIGNAL: i32 = 4024;        // 0xFB8
    pub const OPUS_SET_LSB_DEPTH: i32 = 4036;     // 0xFC4
    pub const OPUS_SET_FORCE_MODE: i32 = 11002;   // 0x2AFA

    pub const OPUS_AUTO: usize = (-1000isize) as usize;
    pub const OPUS_BANDWIDTH_FULLBAND: usize = 1105;
    pub const OPUS_SIGNAL_MUSIC: usize = 3002;
    pub const MODE_CELT_ONLY: usize = 1002;
    pub const OPUS_APPLICATION_AUDIO: i32 = 2049;
    /// Fixed maximum Opus stereo bitrate (510 kbps).
    pub const FIXED_BITRATE_BPS: u32 = 510_000;
}

/// AOB signature definition for resolving function entry points across ASLR / builds.
#[derive(Clone, Copy)]
pub struct Signature {
    pub name: &'static str,
    /// `Some(byte)` matches exact byte, `None` is a wildcard (`??`).
    pub pattern: &'static [Option<u8>],
    /// Exact number of prologue bytes (>= 14) to copy into the trampoline.
    /// Must end on an x64 instruction boundary and contain no RIP-relative operands.
    pub stolen_len: usize,
}

macro_rules! aob {
    ($($tok:tt),* $(,)?) => {
        &[$(aob!(@byte $tok)),*]
    };
    (@byte ?) => { None };
    (@byte $b:literal) => { Some($b) };
}

/// Verified unique AOB signatures (1 match each in both `discord_media.exe` and `Discord.exe`).
pub mod sigs {
    use super::Signature;

    /// `media_engine::conn::Conn::set_codecs(&mut self, selection: &CodecSelection, ...)`
    /// Offset `+0x58` inside `selection` (RDX) is `stereo_send: bool`.
    /// Prologue (19 bytes): `push rbp..rbx; sub rsp, 0x208` (no RIP-rel).
    pub const CONN_SET_CODECS: Signature = Signature {
        name: "Conn::set_codecs",
        pattern: aob![
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
            0x48, 0x81, 0xEC, 0x08, 0x02, 0x00, 0x00,
            0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
            0x48, 0xC7, 0x85, 0x80, 0x01, 0x00, 0x00, 0xFE, 0xFF, 0xFF, 0xFF,
            0x4C, 0x89, 0x8D, 0x48, 0x01, 0x00, 0x00
        ],
        stolen_len: 19,
    };

    /// `OpusEncoder::new(out: *mut u8, payload_type: u32, stereo_enum: u32, cfg: *const u8) -> *mut u8`
    /// `stereo_enum` (R8D): `0` = mono/VOIP, `1` = stereo/AUDIO.
    /// Prologue (15 bytes): `push rbp..rbx; sub rsp, 0xd8` (no RIP-rel).
    pub const OPUS_ENCODER_NEW: Signature = Signature {
        name: "OpusEncoder::new",
        pattern: aob![
            0x55, 0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53,
            0x48, 0x81, 0xEC, 0xD8, 0x00, 0x00, 0x00,
            0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
            0x48, 0xC7, 0x45, 0x50, 0xFE, 0xFF, 0xFF, 0xFF,
            0x4D, 0x89, 0xCE, 0x44, 0x89, 0xC7, 0x89, 0xD3, 0x48, 0x89, 0xCE
        ],
        stolen_len: 15,
    };

    /// C `opus_encoder_create(Fs: i32, channels: i32, application: i32, error: *mut i32) -> *mut c_void`
    /// Prologue (15 bytes): `mov rax, rsp; mov [rax+8], rbx; mov [rax+0x10], rbp; mov [rax+0x18], rsi` (no RIP-rel).
    pub const OPUS_ENCODER_CREATE: Signature = Signature {
        name: "opus_encoder_create",
        pattern: aob![
            0x48, 0x8B, 0xC4,
            0x48, 0x89, 0x58, 0x08,
            0x48, 0x89, 0x68, 0x10,
            0x48, 0x89, 0x70, 0x18,
            0x48, 0x89, 0x78, 0x20,
            0x41, 0x56, 0x48, 0x83, 0xEC, 0x20,
            0x49, 0x8B, 0xD9, 0x41, 0x8B, 0xE8, 0x44, 0x8B, 0xF2, 0x8B, 0xF9,
            0x81, 0xF9, 0x80, 0xBB, 0x00, 0x00
        ],
        stolen_len: 15,
    };

    /// C `opus_encoder_ctl(st: *mut c_void, request: i32, ...) -> i32`
    /// Prologue (15 bytes): `mov [rsp+0x10], edx; mov r11, rsp; mov [r11+0x18], r8; mov [r11+0x20], r9` (no RIP-rel).
    pub const OPUS_ENCODER_CTL: Signature = Signature {
        name: "opus_encoder_ctl",
        pattern: aob![
            0x89, 0x54, 0x24, 0x10,
            0x4C, 0x8B, 0xDC,
            0x4D, 0x89, 0x43, 0x18,
            0x4D, 0x89, 0x4B, 0x20,
            0x53, 0x55, 0x56, 0x57, 0x41, 0x56,
            0x48, 0x81, 0xEC, 0xA0, 0x00, 0x00, 0x00,
            0x48, 0x8B, 0x05, ?, ?, ?, ?,
            0x48, 0x33, 0xC4,
            0x48, 0x89, 0x84, 0x24, 0x90, 0x00, 0x00, 0x00,
            0x4C, 0x63, 0x31, 0x4D, 0x8D, 0x43, 0x18
        ],
        stolen_len: 15,
    };

    /// C `opus_encode_float(st, pcm, frame_size, data, max_data_bytes) -> i32`
    /// Prologue (15 bytes): `mov [rsp+8], rbx; mov [rsp+0x10], rbp; mov [rsp+0x18], rsi` (no RIP-rel).
    pub const OPUS_ENCODE_FLOAT: Signature = Signature {
        name: "opus_encode_float",
        pattern: aob![
            0x48, 0x89, 0x5C, 0x24, 0x08,
            0x48, 0x89, 0x6C, 0x24, 0x10,
            0x48, 0x89, 0x74, 0x24, 0x18,
            0x57, 0x48, 0x83, 0xEC, 0x70,
            0x41, 0x8B, 0xD8, 0x48, 0x8B, 0xFA,
            0x44, 0x8B, 0x81, 0x94, 0x00, 0x00, 0x00,
            0x48, 0x8B, 0xF1,
            0x8B, 0x91, 0xA0, 0x00, 0x00, 0x00,
            0x49, 0x8B, 0xE9, 0x8B, 0xCB,
            0xE8, ?, ?, ?, ?,
            0xC7, 0x44, 0x24, 0x60, 0x01, 0x00, 0x00, 0x00
        ],
        stolen_len: 15,
    };

    /// `VoiceProcessingStage::configure(out, self, capture_channels, sample_rate_hz) -> out`
    /// Offset `+0x67b` inside `self` (RDX) is `multi_channel_capture: bool`;
    /// offset `+0x67e` is `collapse_to_mono: bool` (forces `AudioBuffer.num_active_channels = 1` every frame).
    /// Prologue (19 bytes): `push rbp..rbx; sub rsp, 0xa8` (no RIP-rel).
    pub const VOICE_PROCESSING_CONFIGURE: Signature = Signature {
        name: "VoiceProcessingStage::configure",
        pattern: aob![
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
            0x48, 0x81, 0xEC, 0xA8, 0x00, 0x00, 0x00,
            0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
            0x48, 0xC7, 0x45, 0x20, 0xFE, 0xFF, 0xFF, 0xFF,
            0x45, 0x89, 0xCE, 0x4D, 0x89, 0xC4, 0x49, 0x89, 0xD5, 0x48, 0x89, 0xCB,
            0x48, 0x8B, 0x92, 0x30, 0x06, 0x00, 0x00,
            0x49, 0x8B, 0x8D, 0x40, 0x06, 0x00, 0x00
        ],
        stolen_len: 19,
    };

    /// `AudioProcessing::process_capture(out, self, samples_ptr, samples_len, meta) -> out`
    /// Offset `+0x488` inside `self` (RDX) is `capture_channels: usize`.
    /// Prologue (19 bytes): `push r15..rbx; sub rsp, 0x588` (no RIP-rel).
    pub const APM_PROCESS_CAPTURE: Signature = Signature {
        name: "AudioProcessing::process_capture",
        pattern: aob![
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
            0x48, 0x81, 0xEC, 0x88, 0x05, 0x00, 0x00,
            0x44, 0x0F, 0x29, 0xB4, 0x24, 0x70, 0x05, 0x00, 0x00,
            0x44, 0x0F, 0x29, 0xAC, 0x24, 0x60, 0x05, 0x00, 0x00,
            0x44, 0x0F, 0x29, 0xA4, 0x24, 0x50, 0x05, 0x00, 0x00
        ],
        stolen_len: 19,
    };

    /// `AudioDeviceManager::open_device(this: *mut u8, dir: u8)`
    /// Offset `+0x748` is `capture_format.sample_rate: u32` (48000);
    /// offset `+0x74c` is `capture_format.channels: u16` (default 1 -> forced to 2 for stereo).
    /// Prologue (19 bytes): `push rbp..rbx; sub rsp, 0x188` (no RIP-rel).
    pub const AUDIO_DEV_OPEN_DEVICE: Signature = Signature {
        name: "AudioDeviceManager::open_device",
        pattern: aob![
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
            0x48, 0x81, 0xEC, 0x88, 0x01, 0x00, 0x00,
            0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
            0x48, 0xC7, 0x85, 0x00, 0x01, 0x00, 0x00, 0xFE, 0xFF, 0xFF, 0xFF,
            0x40, 0x88, 0xD6, 0x48, 0x89, 0xCB, 0x0F, 0xB6, 0xC2,
            0x8B, 0xBC, 0xC1, 0x48, 0x07, 0x00, 0x00,
            0x0F, 0xB7, 0x84, 0xC1, 0x4C, 0x07, 0x00, 0x00
        ],
        stolen_len: 19,
    };

    /// `AudioDeviceManager::reopen_device(this: *mut u8, dir: u8, a3: usize, a4: usize)`
    /// Reads the same `capture_format` at `+0x748/+0x74c` when reopening a capture stream.
    /// Prologue (19 bytes): `push rbp..rbx; sub rsp, 0x128` (no RIP-rel).
    pub const AUDIO_DEV_REOPEN_DEVICE: Signature = Signature {
        name: "AudioDeviceManager::reopen_device",
        pattern: aob![
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
            0x48, 0x81, 0xEC, 0x28, 0x01, 0x00, 0x00,
            0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
            0x48, 0xC7, 0x85, 0xA0, 0x00, 0x00, 0x00, 0xFE, 0xFF, 0xFF, 0xFF,
            0x4C, 0x89, 0x8D, 0x90, 0x00, 0x00, 0x00,
            0x4C, 0x89, 0x85, 0x88, 0x00, 0x00, 0x00,
            0x88, 0xD3, 0x48, 0x89, 0xCE, 0x48, 0x81, 0xC1, 0xB0, 0x03, 0x00, 0x00
        ],
        stolen_len: 19,
    };

    pub const ALL: &[Signature] = &[
        CONN_SET_CODECS,
        OPUS_ENCODER_NEW,
        OPUS_ENCODER_CREATE,
        OPUS_ENCODER_CTL,
        OPUS_ENCODE_FLOAT,
        VOICE_PROCESSING_CONFIGURE,
        APM_PROCESS_CAPTURE,
        AUDIO_DEV_OPEN_DEVICE,
        AUDIO_DEV_REOPEN_DEVICE,
    ];
}

/// Minimum and maximum microphone gain boost in decibels.
pub const MIN_GAIN_DB: i16 = -12;
pub const MAX_GAIN_DB: i16 = 30;

/// Runtime audio & overlay UI settings persisted in `phoenix_stereo.ini`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StereoConfig {
    pub enabled: bool,
    /// Built-in microphone volume boost/cut in dB (-12..=+30, default 0 dB).
    pub gain_db: i16,
    /// Force Constant Bitrate (`OPUS_SET_VBR = 0`).
    pub cbr: bool,
    /// Force CELT-only mode (`OPUS_SET_FORCE_MODE = 1002`).
    pub force_celt: bool,
    /// Hint music signal (`OPUS_SET_SIGNAL = 3002`).
    pub music_signal: bool,
    /// Force 20 kHz fullband (`OPUS_SET_MAX_BANDWIDTH = 1105`, `OPUS_SET_BANDWIDTH = 1105`).
    pub fullband: bool,
    /// Disable Opus DTX so quiet stereo audio doesn't cut out (`OPUS_SET_DTX = 0`).
    pub disable_dtx: bool,
    /// Opus encoder complexity 0..=10 (10 = maximum psychoacoustic precision).
    pub complexity: u8,
    /// PCM input bit-depth hint 8..=24 (24 = full f32 dynamic range).
    pub lsb_depth: u8,
    /// Restore raw stereo PCM if APM/Krisp collapses L/R separation to dual-mono.
    pub apm_stereo_guard: bool,
    /// Enable the native docked overlay UI inside Discord Phoenix.
    pub ui_enabled: bool,
    /// Start the overlay UI collapsed to a compact status pill.
    pub ui_minimized: bool,
    /// Dock offset relative to Discord Phoenix client bottom-left (pixels at 96 DPI).
    pub ui_offset_x: i32,
    pub ui_offset_y: i32,
    /// Log periodic per-frame PCM/Opus diagnostics every ~3s.
    pub verbose_stats: bool,
}

impl Default for StereoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            gain_db: 0,
            cbr: true,
            force_celt: true,
            music_signal: true,
            fullband: true,
            disable_dtx: true,
            complexity: 10,
            lsb_depth: 24,
            apm_stereo_guard: true,
            ui_enabled: true,
            ui_minimized: true,
            ui_offset_x: 12,
            ui_offset_y: 86,
            verbose_stats: false,
        }
    }
}

impl StereoConfig {
    pub fn to_ini(&self) -> String {
        format!(
            "# Discord Phoenix Stereo Configuration (by 99f9 - https://github.com/99f9)\n\
             # Opus bitrate is fixed at 510000 bps (510 kbps)\n\
             enabled={}\n\
             gain_db={}\n\
             cbr={}\n\
             force_celt={}\n\
             music_signal={}\n\
             fullband={}\n\
             disable_dtx={}\n\
             complexity={}\n\
             lsb_depth={}\n\
             apm_stereo_guard={}\n\
             ui_enabled={}\n\
             ui_minimized={}\n\
             ui_offset_x={}\n\
             ui_offset_y={}\n\
             verbose_stats={}\n",
            self.enabled,
            self.gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB),
            self.cbr,
            self.force_celt,
            self.music_signal,
            self.fullband,
            self.disable_dtx,
            self.complexity,
            self.lsb_depth,
            self.apm_stereo_guard,
            self.ui_enabled,
            self.ui_minimized,
            self.ui_offset_x,
            self.ui_offset_y,
            self.verbose_stats,
        )
    }

    pub fn from_ini(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                let as_bool = matches!(val, "1" | "true" | "yes" | "on");
                match key {
                    "enabled" => cfg.enabled = as_bool,
                    "gain_db" => {
                        if let Ok(n) = val.parse::<i16>() {
                            cfg.gain_db = n.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                        }
                    }
                    "cbr" => cfg.cbr = as_bool,
                    "force_celt" => cfg.force_celt = as_bool,
                    "music_signal" => cfg.music_signal = as_bool,
                    "fullband" => cfg.fullband = as_bool,
                    "disable_dtx" => cfg.disable_dtx = as_bool,
                    "complexity" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.complexity = n.min(10);
                        }
                    }
                    "lsb_depth" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.lsb_depth = n.clamp(8, 24);
                        }
                    }
                    "apm_stereo_guard" => cfg.apm_stereo_guard = as_bool,
                    "ui_enabled" => cfg.ui_enabled = as_bool,
                    "ui_minimized" => cfg.ui_minimized = as_bool,
                    "ui_offset_x" => {
                        if let Ok(n) = val.parse::<i32>() {
                            cfg.ui_offset_x = n;
                        }
                    }
                    "ui_offset_y" => {
                        if let Ok(n) = val.parse::<i32>() {
                            cfg.ui_offset_y = n;
                        }
                    }
                    "verbose_stats" => cfg.verbose_stats = as_bool,
                    _ => {}
                }
            }
        }
        cfg
    }
}

/// Scans `haystack` for all offsets matching `pattern` (`None` = wildcard).
///
/// Uses the longest concrete byte run (up to 4 bytes packed into a `u32`, or a rare
/// 1-byte anchor) to scan multi-hundred-MB `.text` sections quickly.
pub fn scan_aob(haystack: &[u8], pattern: &[Option<u8>]) -> Vec<usize> {
    let plen = pattern.len();
    if plen == 0 || haystack.len() < plen {
        return Vec::new();
    }

    // Find the longest contiguous concrete run inside `pattern`.
    let mut best_start = 0usize;
    let mut best_len = 0usize;
    let mut cur_start = 0usize;
    let mut cur_len = 0usize;
    for (idx, b) in pattern.iter().enumerate() {
        if b.is_some() {
            if cur_len == 0 {
                cur_start = idx;
            }
            cur_len += 1;
            if cur_len > best_len {
                best_start = cur_start;
                best_len = cur_len;
            }
        } else {
            cur_len = 0;
        }
    }
    if best_len == 0 {
        return Vec::new();
    }

    let max_start = haystack.len() - plen;
    let mut hits = Vec::new();

    if best_len >= 4 {
        // Pack 4 concrete bytes into a u32 for fast unaligned scanning.
        let needle = u32::from_ne_bytes([
            pattern[best_start].unwrap(),
            pattern[best_start + 1].unwrap(),
            pattern[best_start + 2].unwrap(),
            pattern[best_start + 3].unwrap(),
        ]);
        let mut i = 0usize;
        while i <= max_start {
            let off = i + best_start;
            let word = u32::from_ne_bytes([
                haystack[off],
                haystack[off + 1],
                haystack[off + 2],
                haystack[off + 3],
            ]);
            if word == needle {
                let mut matched = true;
                for (k, pat_b) in pattern.iter().enumerate() {
                    if let Some(b) = *pat_b {
                        if haystack[i + k] != b {
                            matched = false;
                            break;
                        }
                    }
                }
                if matched {
                    hits.push(i);
                }
            }
            i += 1;
        }
    } else {
        let anchor_byte = pattern[best_start].unwrap();
        let mut i = 0usize;
        while i <= max_start {
            if haystack[i + best_start] == anchor_byte {
                let mut matched = true;
                for (k, pat_b) in pattern.iter().enumerate() {
                    if let Some(b) = *pat_b {
                        if haystack[i + k] != b {
                            matched = false;
                            break;
                        }
                    }
                }
                if matched {
                    hits.push(i);
                }
            }
            i += 1;
        }
    }
    hits
}

/// Minimal PE64 section descriptor parsed from either a disk image or loaded module.
#[derive(Clone, Copy, Debug)]
pub struct TextSection {
    pub rva: usize,
    pub virtual_size: usize,
    pub raw_offset: usize,
    pub raw_size: usize,
    pub image_base: u64,
}

/// Parses the `.text` section from a PE64 header buffer (at least 4096 bytes).
pub fn parse_pe64_text(header: &[u8]) -> Option<TextSection> {
    if header.len() < 0x100 || &header[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u32::from_le_bytes(header[0x3C..0x40].try_into().ok()?) as usize;
    if pe_off + 24 > header.len() || &header[pe_off..pe_off + 4] != b"PE\0\0" {
        return None;
    }
    let coff = pe_off + 4;
    let num_sections = u16::from_le_bytes(header[coff + 2..coff + 4].try_into().ok()?) as usize;
    let opt_size = u16::from_le_bytes(header[coff + 16..coff + 18].try_into().ok()?) as usize;
    let opt = coff + 20;
    if opt + opt_size > header.len() || opt_size < 112 {
        return None;
    }
    let magic = u16::from_le_bytes(header[opt..opt + 2].try_into().ok()?);
    if magic != 0x20B {
        return None; // Not PE32+ (x64)
    }
    let image_base = u64::from_le_bytes(header[opt + 24..opt + 32].try_into().ok()?);
    let sec_table = opt + opt_size;
    if sec_table + num_sections * 40 > header.len() {
        return None;
    }
    for i in 0..num_sections {
        let s = sec_table + i * 40;
        let name = &header[s..s + 8];
        if name.starts_with(b".text\0") || name == b".text\0\0\0" {
            let virtual_size = u32::from_le_bytes(header[s + 8..s + 12].try_into().ok()?) as usize;
            let rva = u32::from_le_bytes(header[s + 12..s + 16].try_into().ok()?) as usize;
            let raw_size = u32::from_le_bytes(header[s + 16..s + 20].try_into().ok()?) as usize;
            let raw_offset = u32::from_le_bytes(header[s + 20..s + 24].try_into().ok()?) as usize;
            return Some(TextSection {
                rva,
                virtual_size,
                raw_offset,
                raw_size,
                image_base,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_ini_round_trip() {
        let cfg = StereoConfig {
            enabled: true,
            gain_db: 12,
            cbr: false,
            force_celt: true,
            music_signal: false,
            fullband: true,
            disable_dtx: false,
            complexity: 9,
            lsb_depth: 24,
            apm_stereo_guard: false,
            ui_enabled: true,
            ui_minimized: false,
            ui_offset_x: 42,
            ui_offset_y: 120,
            verbose_stats: true,
        };
        let parsed = StereoConfig::from_ini(&cfg.to_ini());
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn aob_scan_wildcards() {
        let data = [0x10, 0x20, 0x30, 0xAA, 0x40, 0x50, 0x20, 0x30, 0xBB, 0x40];
        let pat = [Some(0x20), Some(0x30), None, Some(0x40)];
        assert_eq!(scan_aob(&data, &pat), vec![1, 6]);
    }
}
