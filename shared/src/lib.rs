//! Shared configuration, Opus ctl constants, structural hook resolver, x64 prologue
//! length decoder, and GitHub update checker for Discord Phoenix Stereo.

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
    pub const OPUS_SET_VBR_CONSTRAINT: i32 = 4020;// 0xFB4
    pub const OPUS_SET_FORCE_CHANNELS: i32 = 4022;// 0xFB6
    pub const OPUS_SET_SIGNAL: i32 = 4024;        // 0xFB8
    pub const OPUS_SET_LSB_DEPTH: i32 = 4036;     // 0xFC4
    pub const OPUS_SET_FORCE_MODE: i32 = 11002;   // 0x2AFA

    pub const OPUS_AUTO: usize = (-1000isize) as usize;
    pub const OPUS_BANDWIDTH_FULLBAND: usize = 1105;
    pub const OPUS_SIGNAL_MUSIC: usize = 3002;
    pub const MODE_CELT_ONLY: usize = 1002;
    pub const OPUS_APPLICATION_AUDIO: i32 = 2049;
    /// Default voice call stereo bitrate in kbps (`320` avoids 510k MTU/jitter dropouts; `0` = Auto).
    pub const DEFAULT_BITRATE_KBPS: u16 = 320;
    /// Maximum Opus stereo bitrate in kbps.
    pub const MAX_BITRATE_KBPS: u16 = 510;
}

/// Minimal x86_64 instruction-length decoder (covering MSVC/LLVM Rust prologues).
/// Returns `None` for unsupported opcodes, direct relative branches (`E8`/`E9`),
/// or RIP-relative memory operands (`mod=0, rm=5`) that cannot be copied raw into a trampoline.
fn insn_len_no_rip(code: &[u8]) -> Option<usize> {
    let mut i = 0usize;

    // Legacy prefixes
    let mut has_66 = false;
    while i < code.len() && matches!(code[i], 0x66 | 0x67 | 0xF0 | 0xF2 | 0xF3 | 0x2E | 0x3E) {
        if code[i] == 0x66 {
            has_66 = true;
        }
        i += 1;
        if i > 4 {
            return None;
        }
    }
    if i >= code.len() {
        return None;
    }

    // Optional REX prefix
    let mut rex = 0u8;
    if (code[i] & 0xF0) == 0x40 {
        rex = code[i];
        i += 1;
        if i >= code.len() {
            return None;
        }
    }
    let rex_w = (rex & 0x08) != 0;

    let op = code[i];
    i += 1;

    match op {
        // push/pop reg, nop (never steal `ret` 0xC3 to avoid overrunning tiny functions)
        0x50..=0x5F | 0x90 => Some(i),
        // push imm8 / mov r8, imm8
        0x6A | 0xB0..=0xB7 => (i + 1 <= code.len()).then_some(i + 1),
        // push imm32 (imm16 with 0x66)
        0x68 => {
            let imm = if has_66 { 2 } else { 4 };
            (i + imm <= code.len()).then_some(i + imm)
        }
        // mov reg, imm32 / mov reg16, imm16 / movabs reg, imm64
        0xB8..=0xBF => {
            let imm = if rex_w {
                8
            } else if has_66 {
                2
            } else {
                4
            };
            (i + imm <= code.len()).then_some(i + imm)
        }
        // Two-byte opcode 0F xx
        0x0F => {
            if i >= code.len() {
                return None;
            }
            let op2 = code[i];
            i += 1;
            match op2 {
                // movzx / movsx / movups / movaps / movdqa / imul / cmovcc
                0x10 | 0x11 | 0x28 | 0x29 | 0x40..=0x4F | 0xAF | 0xB6 | 0xB7 | 0xBE | 0xBF => {
                    modrm_len_no_rip(code, i)
                }
                _ => None,
            }
        }
        // ALU r/m, imm8 / mov r/m8, imm8
        0x83 | 0xC6 => modrm_len_no_rip(code, i).and_then(|n| (n + 1 <= code.len()).then_some(n + 1)),
        // ALU r/m, imm32 / mov r/m, imm32 (imm16 when 0x66 without REX.W)
        0x81 | 0xC7 => {
            let imm = if has_66 && !rex_w { 2 } else { 4 };
            modrm_len_no_rip(code, i).and_then(|n| (n + imm <= code.len()).then_some(n + imm))
        }
        // mov / lea / add / sub / xor / cmp / test / and / or with ModR/M
        0x00..=0x03
        | 0x08..=0x0B
        | 0x20..=0x23
        | 0x28..=0x2B
        | 0x30..=0x33
        | 0x38..=0x3B
        | 0x63
        | 0x84..=0x8B
        | 0x8D => modrm_len_no_rip(code, i),
        _ => None,
    }
}

fn modrm_len_no_rip(code: &[u8], mut i: usize) -> Option<usize> {
    if i >= code.len() {
        return None;
    }
    let modrm = code[i];
    i += 1;
    let md = modrm >> 6;
    let rm = modrm & 7;

    if md != 3 && rm == 4 {
        if i >= code.len() {
            return None;
        }
        let sib = code[i];
        i += 1;
        let base = sib & 7;
        if md == 0 && base == 5 {
            i += 4;
        }
    }

    match md {
        0 => {
            if rm == 5 {
                // RIP-relative disp32 cannot be copied verbatim without relocation
                return None;
            }
        }
        1 => i += 1,
        2 => i += 4,
        _ => {}
    }

    (i <= code.len()).then_some(i)
}

/// Computes the exact number of prologue bytes (`>= 14`, `<= 32`) ending on an x86_64
/// instruction boundary with no RIP-relative operands, suitable for `InlineHook::install`.
pub fn calc_stolen_len(code: &[u8]) -> Option<usize> {
    let mut total = 0usize;
    while total < 14 {
        let step = insn_len_no_rip(&code[total..])?;
        total += step;
        if total > 32 {
            return None;
        }
    }
    Some(total)
}

macro_rules! aob {
    ($($tok:tt),* $(,)?) => {
        &[$(aob!(@byte $tok)),*]
    };
    (@byte ?) => { None };
    (@byte $b:literal) => { Some($b) };
}

const PAT_OPUS_ENCODER_NEW: &[Option<u8>] = aob![
    0x55, 0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53,
    0x48, 0x81, 0xEC, ?, 0x00, 0x00, 0x00,
    0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
    0x48, 0xC7, 0x45, ?, 0xFE, 0xFF, 0xFF, 0xFF,
    0x4D, 0x89, 0xCE, 0x44, 0x89, 0xC7, 0x89, 0xD3, 0x48, 0x89, 0xCE
];

const PAT_BETA_REOPEN_DEV: &[Option<u8>] = aob![
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
    0x48, 0x81, 0xEC, 0x28, 0x01, 0x00, 0x00,
    0x48, 0x8D, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,
    0x48, 0xC7, 0x85, 0xA0, 0x00, 0x00, 0x00, 0xFE, 0xFF, 0xFF, 0xFF,
    0x4C, 0x89, 0x8D, 0x90, 0x00, 0x00, 0x00,
    0x4C, 0x89, 0x85, 0x88, 0x00, 0x00, 0x00,
    0x88, 0xD3, 0x48, 0x89, 0xCE, 0x48, 0x81, 0xC1, 0xB0, 0x03, 0x00, 0x00
];

/// Resolved RVAs and auto-extracted struct offsets for all stereo hooks.
/// Works across Official Discord Phoenix 2.0 (`discord_media_core.dll`, Stable / PTB / Canary)
/// and Legacy Discord Phoenix Beta (`Discord.exe` / `discord_media.exe`).
#[derive(Clone, Copy, Debug)]
pub struct ResolvedStereo {
    pub opus_encoder_ctl: Option<usize>,
    pub opus_encode_float: Option<usize>,
    pub opus_encoder_create: Option<usize>,
    pub opus_encoder_new: Option<usize>,
    pub conn_set_codecs: Option<usize>,
    pub voice_proc_configure: Option<usize>,
    pub apm_process_capture: Option<usize>,
    pub audio_dev_open: Option<usize>,
    pub audio_dev_reopen: Option<usize>,
    /// Phoenix 2.0 `audio_pipeline::tap::TapProducer::push` (fixes mono tap pitch).
    pub tap_producer_push: Option<usize>,
    /// Phoenix 2.0 `opus::Encoder::new` (upgrades Voice Message encoder Mono/Voip -> Stereo/Audio).
    pub raw_opus_encoder_new: Option<usize>,
    /// Phoenix 2.0 `opus::Encoder::encode_float` (feeds true 2ch 1920-float stereo into Voice Messages).
    pub raw_opus_encode_float: Option<usize>,
    /// Phoenix 2.0 `OggOpusWriter::new` (sets RFC 7845 `OpusHead` channel count `1 -> 2`).
    pub ogg_opus_writer_new: Option<usize>,
    /// Phoenix 2.0 `audio_pipeline::create_tap` (upgrades Mic Test 200ms & Voice Msg 2000ms taps to 2ch).
    pub create_tap: Option<usize>,
    /// Phoenix 2.0 `TapConsumer::read` (reads full 2ch stereo for Mic Test loopback & Voice Messages).
    pub tap_consumer_read: Option<usize>,
    /// Phoenix 2.0 `mix_into_output` (SIMD stereo->stereo output mixer for Mic Test loopback).
    pub mix_into_output: Option<usize>,
    /// Phoenix 2.0 `mix_mono_to_stereo_const_gain` (steady-state Mic Test loopback redirector).
    pub mix_mono_const_gain: Option<usize>,
    /// Auto-extracted `AudioDeviceManager` capture format offsets:
    /// `+0x738 / +0x73c` or `+0x820 / +0x824` on Official Phoenix 2.0, `+0x748 / +0x74c` on Legacy Beta.
    pub capture_sr_off: usize,
    pub capture_ch_off: usize,
    /// Auto-extracted `TapProducer::channels` (`u16`) offset (`+0x20` on Phoenix 2.0).
    pub tap_ch_off: usize,
    /// Auto-extracted `TapConsumer::channels` (`u16`) offset (`+0x2c` on Phoenix 2.0).
    pub tap_consumer_ch_off: usize,
    /// Auto-extracted `OggOpusHeaderConfig::channels` (`u8`) offset (`+0x36` on Phoenix 2.0).
    pub ogg_header_ch_off: usize,
    /// Auto-extracted `CodecSelection::stereo_send` (`bool`) offset (`+0x58`).
    pub selection_stereo_off: usize,
    /// Auto-extracted `opus::Encoder` raw `OpusEncoder*` pointer offset (`+0x28` on Phoenix 2.0).
    pub raw_opus_st_off: usize,
    /// Auto-extracted `opus::Encoder` channel enum (`0=Mono, 1=Stereo`) offset (`+0x32` on Phoenix 2.0).
    pub raw_opus_ch_off: usize,
}

impl ResolvedStereo {
    pub const TOTAL_HOOKS: usize = 17;
    pub const LEGACY_HOOKS: usize = 9;

    /// Returns `(name, rva, required_on_legacy_beta)` for every hook entry.
    pub fn entries(&self) -> [(&'static str, Option<usize>, bool); 17] {
        [
            ("Conn::set_codecs", self.conn_set_codecs, true),
            ("OpusEncoder::new", self.opus_encoder_new, true),
            ("opus_encoder_create", self.opus_encoder_create, true),
            ("opus_encoder_ctl", self.opus_encoder_ctl, true),
            ("opus_encode_float", self.opus_encode_float, true),
            ("VoiceProcessingStage::configure", self.voice_proc_configure, true),
            ("AudioProcessing::process_capture", self.apm_process_capture, true),
            ("AudioDeviceManager::open_device", self.audio_dev_open, true),
            ("AudioDeviceManager::reopen_device", self.audio_dev_reopen, true),
            ("TapProducer::push", self.tap_producer_push, false),
            ("opus::Encoder::new (VoiceMsg)", self.raw_opus_encoder_new, false),
            ("opus::Encoder::encode_float", self.raw_opus_encode_float, false),
            ("OggOpusWriter::new (OpusHead)", self.ogg_opus_writer_new, false),
            ("audio_pipeline::create_tap", self.create_tap, false),
            ("TapConsumer::read", self.tap_consumer_read, false),
            ("mix_into_output (Loopback)", self.mix_into_output, false),
            ("mix_mono_const_gain (Loopback)", self.mix_mono_const_gain, false),
        ]
    }

    pub fn resolved_count(&self) -> usize {
        self.entries().iter().filter(|(_, rva, _)| rva.is_some()).count()
    }
}

/// Binary-searches a PE64 `.pdata` `RUNTIME_FUNCTION` table (`12` bytes per entry)
/// to find `(begin_rva, end_rva)` enclosing `rva`.
pub fn pdata_enclosing_function(pdata: &[u8], rva: usize) -> Option<(usize, usize)> {
    let count = pdata.len() / 12;
    if count == 0 {
        return None;
    }
    let target = rva as u32;
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = mid * 12;
        let begin = u32::from_le_bytes(pdata[off..off + 4].try_into().ok()?);
        let end = u32::from_le_bytes(pdata[off + 4..off + 8].try_into().ok()?);
        if target < begin {
            hi = mid;
        } else if target >= end {
            lo = mid + 1;
        } else {
            return Some((begin as usize, end as usize));
        }
    }
    None
}

fn text_slice<'a>(text: &'a [u8], text_rva: usize, rva: usize, len: usize) -> Option<&'a [u8]> {
    let off = rva.checked_sub(text_rva)?;
    let end = off.checked_add(len)?;
    text.get(off..end)
}

fn find_first_call_in(text: &[u8], text_rva: usize, start_rva: usize, max_scan: usize) -> Option<(usize, usize)> {
    let code = text_slice(text, text_rva, start_rva, max_scan)?;
    for i in 0..code.len().saturating_sub(5) {
        if code[i] == 0xE8 {
            let rel = i32::from_le_bytes([code[i + 1], code[i + 2], code[i + 3], code[i + 4]]);
            let call_rva = start_rva + i;
            let dst = ((call_rva as isize).wrapping_add(5).wrapping_add(rel as isize)) as usize;
            if dst >= text_rva && (dst - text_rva) < text.len() {
                return Some((call_rva, dst));
            }
        }
    }
    None
}

fn walk_back_to_prologue(text: &[u8], hit_off: usize, max_back: usize, prefix: &[u8]) -> Option<usize> {
    let start = hit_off.saturating_sub(max_back);
    let mut i = hit_off;
    while i >= start {
        if i + prefix.len() <= text.len() && &text[i..i + prefix.len()] == prefix {
            return Some(i);
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    None
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    if nlen == 0 || nlen > hay.len() {
        return None;
    }
    let max_start = hay.len() - nlen;
    if nlen >= 4 {
        let first4 = u32::from_ne_bytes([needle[0], needle[1], needle[2], needle[3]]);
        let mut i = 0usize;
        while i <= max_start {
            let word = u32::from_ne_bytes([hay[i], hay[i + 1], hay[i + 2], hay[i + 3]]);
            if word == first4 && (nlen == 4 || &hay[i + 4..i + nlen] == &needle[4..]) {
                return Some(i);
            }
            i += 1;
        }
        None
    } else if nlen == 3 {
        let b0 = needle[0];
        let b1 = needle[1];
        let b2 = needle[2];
        let mut i = 0usize;
        while i <= max_start {
            if hay[i] == b0 && hay[i + 1] == b1 && hay[i + 2] == b2 {
                return Some(i);
            }
            i += 1;
        }
        None
    } else {
        hay.windows(nlen).position(|w| w == needle)
    }
}

/// Structurally resolves all stereo, Self-Mic Test, and Voice Message hooks and version-specific
/// struct offsets inside a PE64 `.text` section (`discord_media_core.dll` on Phoenix 2.0, or
/// `Discord.exe` / `discord_media.exe` on Legacy Beta).
pub fn resolve_stereo_hooks(text: &[u8], text_rva: usize) -> ResolvedStereo {
    resolve_stereo_hooks_with_pdata(text, text_rva, None)
}

/// Same as `resolve_stereo_hooks`, using optional PE64 `.pdata` `RUNTIME_FUNCTION` bounds
/// for LLVM-resilient function boundary resolution across Stable and Canary builds.
pub fn resolve_stereo_hooks_with_pdata(
    text: &[u8],
    text_rva: usize,
    pdata: Option<&[u8]>,
) -> ResolvedStereo {
    // 1. OpusEncoder::new
    let opus_new_hits = scan_aob(text, PAT_OPUS_ENCODER_NEW);
    let opus_encoder_new = if opus_new_hits.len() == 1 {
        Some(text_rva + opus_new_hits[0])
    } else {
        None
    };

    // 2. opus_encoder_create & 3. opus_encoder_ctl traced structurally from OpusEncoder::new
    let mut raw_opus_encoder_new = None;
    let mut raw_opus_st_off = 0x28usize;
    let mut raw_opus_ch_off = 0x32usize;
    let mut opus_encoder_create = None;
    let mut opus_encoder_ctl = None;
    if let Some(new_rva) = opus_encoder_new {
        // 1st call in OpusEncoder::new -> `opus::Encoder::new` -> 1st call = opus_encoder_create (checks 48000 = 0xbb80)
        if let Some((_, wrap_create)) = find_first_call_in(text, text_rva, new_rva + 0x20, 0x40) {
            if let Some((_, cand_create)) = find_first_call_in(text, text_rva, wrap_create, 0x60) {
                if let Some(cb) = text_slice(text, text_rva, cand_create, 0x50) {
                    if find_subslice(cb, &[0x81, 0xF9, 0x80, 0xBB, 0x00, 0x00]).is_some() {
                        raw_opus_encoder_new = Some(wrap_create);
                        opus_encoder_create = Some(cand_create);
                        // Extract `opus::Encoder::{raw_st, ch_enum}` offsets structurally from `opus::Encoder::new`:
                        //   `48 89 4x <st_off> C6 4x <st_off+8> FF` (stores raw OpusEncoder* + sentinel byte)
                        //   `B3 02 88 5x <ch_off>` (stores channel enum tag byte)
                        if let Some(wb) = text_slice(text, text_rva, wrap_create, 0x100) {
                            for w in wb.windows(8) {
                                if w[0] == 0x48
                                    && w[1] == 0x89
                                    && (w[2] & 0xF8) == 0x40
                                    && (0x10..=0x60).contains(&w[3])
                                    && w[4] == 0xC6
                                    && w[5] == w[2]
                                    && w[6] == w[3].wrapping_add(8)
                                    && w[7] == 0xFF
                                {
                                    raw_opus_st_off = w[3] as usize;
                                    break;
                                }
                            }
                            for w in wb.windows(5) {
                                if w[0] == 0xB3
                                    && w[1] == 0x02
                                    && w[2] == 0x88
                                    && (w[3] & 0xF8) == 0x58
                                    && (0x20..=0x60).contains(&w[4])
                                {
                                    raw_opus_ch_off = w[4] as usize;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        // `mov r9d, 0xfa00` (64000 bps) -> next call -> wrapper -> 1st call = opus_encoder_ctl
        if let Some(nb) = text_slice(text, text_rva, new_rva, 0x140) {
            if let Some(p64k) = find_subslice(nb, &[0x41, 0xB9, 0x00, 0xFA, 0x00, 0x00]) {
                if let Some((_, wrap_ctl)) = find_first_call_in(text, text_rva, new_rva + p64k + 6, 0x20)
                {
                    if let Some((_, cand_ctl)) = find_first_call_in(text, text_rva, wrap_ctl, 0x50) {
                        if let Some(cb) = text_slice(text, text_rva, cand_ctl, 16) {
                            if cb.starts_with(&[0x89, 0x54, 0x24, 0x10]) {
                                opus_encoder_ctl = Some(cand_ctl);
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. opus_encode_float (lives right before opus_encoder_ctl in libopus; verify +0x60 = 1)
    let mut opus_encode_float = None;
    let enc_prol = &[
        0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18,
        0x57, 0x48, 0x83, 0xEC, 0x70,
    ];
    let enc_marker = &[0xC7, 0x44, 0x24, 0x60, 0x01, 0x00, 0x00, 0x00];
    if let Some(ctl_rva) = opus_encoder_ctl {
        let ctl_off = ctl_rva - text_rva;
        let lo = ctl_off.saturating_sub(0x400);
        if let Some(rel) = find_subslice(&text[lo..ctl_off], enc_prol) {
            let cand = lo + rel;
            if cand + 0x50 <= text.len()
                && find_subslice(&text[cand..cand + 0x50], enc_marker).is_some()
            {
                opus_encode_float = Some(text_rva + cand);
            }
        }
    }
    if opus_encode_float.is_none() {
        let mut off = 0usize;
        let mut hits = Vec::new();
        while off + 0x50 <= text.len() {
            if let Some(rel) = find_subslice(&text[off..], enc_prol) {
                let p = off + rel;
                if p + 0x50 <= text.len()
                    && find_subslice(&text[p..p + 0x50], enc_marker).is_some()
                {
                    hits.push(text_rva + p);
                }
                off = p + enc_prol.len();
            } else {
                break;
            }
        }
        if hits.len() == 1 {
            opus_encode_float = Some(hits[0]);
        }
    }

    // Fallback for opus_encoder_ctl & opus_encoder_create directly adjacent to opus_encode_float
    if let Some(enc_rva) = opus_encode_float {
        let enc_off = enc_rva - text_rva;
        if opus_encoder_ctl.is_none() {
            let hi = (enc_off + 0x200).min(text.len());
            if let Some(rel) = find_subslice(&text[enc_off..hi], &[0x89, 0x54, 0x24, 0x10]) {
                opus_encoder_ctl = Some(text_rva + enc_off + rel);
            }
        }
        if opus_encoder_create.is_none() {
            let lo = enc_off.saturating_sub(0x600);
            if let Some(rel) =
                find_subslice(&text[lo..enc_off], &[0x81, 0xF9, 0x80, 0xBB, 0x00, 0x00])
            {
                let cmp_off = lo + rel;
                let fn_off = walk_back_to_prologue(text, cmp_off, 0x38, &[0x48, 0x8B, 0xC4])
                    .or_else(|| {
                        walk_back_to_prologue(
                            text,
                            cmp_off,
                            0x38,
                            &[0x48, 0x89, 0x5C, 0x24, 0x08],
                        )
                    });
                if let Some(fo) = fn_off {
                    opus_encoder_create = Some(text_rva + fo);
                }
            }
        }
    }

    // 5. Conn::set_codecs (`[rdx+0x28]`, `[rdx+0x30]`, `lea rcx, [rdx+0x38]`, `shl <reg>, 5`)
    //    Order- and register-independent across Beta 0.1.x, Stable 2.0, and Canary 2.0.101441+.
    let mut conn_hits = Vec::new();
    let mut pos = 0usize;
    while pos + 0x40 <= text.len() {
        if let Some(rel) = find_subslice(&text[pos..], &[0x48, 0x8D, 0x4A, 0x38]) {
            let p = pos + rel;
            let win = &text[p.saturating_sub(24)..p.saturating_add(44).min(text.len())];
            let has_load_28 = win.windows(4).any(|w| {
                (w[0] == 0x48 || w[0] == 0x4C)
                    && w[1] == 0x8B
                    && (w[2] & 0xC7) == 0x42
                    && w[3] == 0x28
            });
            let has_load_30 = has_load_28
                && win.windows(4).any(|w| {
                    (w[0] == 0x48 || w[0] == 0x4C)
                        && w[1] == 0x8B
                        && (w[2] & 0xC7) == 0x42
                        && w[3] == 0x30
                });
            let has_shl5 = has_load_30
                && win.windows(4).any(|w| {
                    (w[0] == 0x48 || w[0] == 0x49)
                        && w[1] == 0xC1
                        && (0xE0..=0xE7).contains(&w[2])
                        && w[3] == 0x05
                });
            if has_shl5 {
                if let Some(fn_off) = walk_back_to_prologue(
                    text,
                    p,
                    0x60,
                    &[
                        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
                        0x48, 0x81, 0xEC,
                    ],
                ) {
                    if let (Some(&b1), Some(&b2)) = (text.get(fn_off + 16), text.get(fn_off + 17)) {
                        if (0x01..=0x04).contains(&b1) && b2 == 0x00 {
                            conn_hits.push(text_rva + fn_off);
                        }
                    }
                }
            }
            pos = p + 4;
        } else {
            break;
        }
    }
    conn_hits.dedup();
    let conn_set_codecs = if conn_hits.len() == 1 {
        Some(conn_hits[0])
    } else {
        None
    };

    // Extract `CodecSelection::stereo_send` offset dynamically from `Conn::set_codecs`:
    // `0F B6 [40..47] <off>  88 85 <disp32>  0F 10` (reads `selection.stereo_send` into stack frame).
    let mut selection_stereo_off = 0x58usize;
    if let Some(conn_rva) = conn_set_codecs {
        if let Some(body) = text_slice(text, text_rva, conn_rva, 0x900) {
            for w in body.windows(12) {
                if w[0] == 0x0F
                    && w[1] == 0xB6
                    && (w[2] & 0xF8) == 0x40
                    && (0x40..=0x80).contains(&w[3])
                    && w[4] == 0x88
                    && w[5] == 0x85
                    && w[8] == 0x00
                    && w[9] == 0x00
                    && w[10] == 0x0F
                    && w[11] == 0x10
                {
                    selection_stereo_off = w[3] as usize;
                    break;
                }
            }
        }
    }

    // 6. VoiceProcessingStage::configure (`mov rdx, [rdx+0x630]` + `+0x67b` + `+0x67e`)
    let mut vp_hits = Vec::new();
    pos = 0;
    while pos + 0x70 <= text.len() {
        if let Some(rel) = find_subslice(&text[pos..], &[0x48, 0x8B, 0x92, 0x30, 0x06, 0x00, 0x00])
        {
            let p = pos + rel;
            let win = &text[p..p.saturating_add(0x70).min(text.len())];
            if find_subslice(win, &[0x7B, 0x06, 0x00, 0x00]).is_some()
                && find_subslice(win, &[0x7E, 0x06, 0x00, 0x00]).is_some()
            {
                if let Some(fn_off) = walk_back_to_prologue(text, p, 0x50, &[0x55, 0x41, 0x57]) {
                    vp_hits.push(text_rva + fn_off);
                }
            }
            pos = p + 7;
        } else {
            break;
        }
    }
    vp_hits.dedup();
    let voice_proc_configure = if vp_hits.len() == 1 {
        Some(vp_hits[0])
    } else {
        None
    };

    // 7. AudioProcessing::process_capture (`mov reg, [rdx+0x488]` + `imul 0x1e0`)
    let mut apm_hits = Vec::new();
    pos = 0;
    while pos + 0x50 <= text.len() {
        if let Some(rel) = find_subslice(&text[pos..], &[0x88, 0x04, 0x00, 0x00]) {
            let p = pos + rel;
            if p >= 3 && text[p - 3] == 0x4C && text[p - 2] == 0x8B {
                let win = &text[p..p.saturating_add(48).min(text.len())];
                if find_subslice(win, &[0xE0, 0x01, 0x00, 0x00]).is_some() {
                    if let Some(fn_off) = walk_back_to_prologue(
                        text,
                        p,
                        0x80,
                        &[
                            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
                        ],
                    ) {
                        apm_hits.push(text_rva + fn_off);
                    }
                }
            }
            pos = p + 4;
        } else {
            break;
        }
    }
    apm_hits.dedup();
    let apm_process_capture = if apm_hits.len() == 1 {
        Some(apm_hits[0])
    } else {
        None
    };

    // 8. AudioDeviceManager::open_device (`movzx eax, dl` + capture_format sr/ch loads)
    let mut open_hits: Vec<(usize, usize, usize)> = Vec::new();
    pos = 0;
    while pos + 24 <= text.len() {
        if let Some(rel) = find_subslice(&text[pos..], &[0x0F, 0xB6, 0xC2]) {
            let p = pos + rel;
            let win = &text[p + 3..p.saturating_add(24).min(text.len())];
            // Beta: `8B BC C1 48 07 00 00 | 0F B7 84 C1 4C 07 00 00`
            // 2.0:  `C1 E0 03 | 8B BC 01 38 07 00 00 | 0F B7 9C 01 3C 07 00 00`
            if let Some(m8b) = find_subslice(win, &[0x8B, 0xBC]) {
                if m8b + 15 <= win.len()
                    && win[m8b + 7] == 0x0F
                    && win[m8b + 8] == 0xB7
                    && win[m8b + 10] == win[m8b + 2]
                {
                    let sr_off = u32::from_le_bytes([
                        win[m8b + 3],
                        win[m8b + 4],
                        win[m8b + 5],
                        win[m8b + 6],
                    ]) as usize;
                    let ch_off = u32::from_le_bytes([
                        win[m8b + 11],
                        win[m8b + 12],
                        win[m8b + 13],
                        win[m8b + 14],
                    ]) as usize;
                    if (0x600..=0x1200).contains(&sr_off) && ch_off == sr_off + 4 {
                        let fn_rva_opt = pdata
                            .and_then(|pd| pdata_enclosing_function(pd, text_rva + p))
                            .map(|(fb, _)| fb)
                            .or_else(|| {
                                walk_back_to_prologue(
                                    text,
                                    p,
                                    0x70,
                                    &[
                                        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
                                        0x56, 0x57, 0x53,
                                    ],
                                )
                                .or_else(|| {
                                    walk_back_to_prologue(
                                        text,
                                        p,
                                        0x70,
                                        &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53],
                                    )
                                })
                                .map(|fo| text_rva + fo)
                            });
                        if let Some(fn_rva) = fn_rva_opt {
                            open_hits.push((fn_rva, sr_off, ch_off));
                        }
                    }
                }
            }
            pos = p + 3;
        } else {
            break;
        }
    }
    open_hits.dedup_by_key(|x| x.0);
    let (audio_dev_open, capture_sr_off, capture_ch_off) = if open_hits.len() == 1 {
        (Some(open_hits[0].0), open_hits[0].1, open_hits[0].2)
    } else {
        (None, 0x748, 0x74c)
    };

    // 9. AudioDeviceManager::reopen_device
    let mut audio_dev_reopen = {
        let h = scan_aob(text, PAT_BETA_REOPEN_DEV);
        if h.len() == 1 {
            Some(text_rva + h[0])
        } else {
            None
        }
    };
    if audio_dev_reopen.is_none() {
        if let Some(open_rva) = audio_dev_open {
            let open_off = open_rva - text_rva;
            let lo = open_off.saturating_sub(0x40000);
            let mut cands = Vec::new();
            for i in lo..open_off.saturating_sub(5) {
                if text[i] == 0xE8 {
                    let rel =
                        i32::from_le_bytes([text[i + 1], text[i + 2], text[i + 3], text[i + 4]]);
                    let dst = (((text_rva + i) as isize)
                        .wrapping_add(5)
                        .wrapping_add(rel as isize)) as usize;
                    if dst == open_rva {
                        let caller_rva = pdata
                            .and_then(|pd| pdata_enclosing_function(pd, text_rva + i))
                            .map(|(fb, _)| fb)
                            .or_else(|| {
                                walk_back_to_prologue(
                                    text,
                                    i,
                                    0x800,
                                    &[
                                        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
                                        0x56, 0x57, 0x53,
                                    ],
                                )
                                .map(|fo| text_rva + fo)
                            });
                        if let Some(fn_rva) = caller_rva {
                            if let Some(hdr) = text_slice(text, text_rva, fn_rva, 0x50) {
                                if find_subslice(hdr, &[0x89, 0xD3, 0x48, 0x89, 0xCE, 0x48, 0x83, 0xB9]).is_some()
                                    || find_subslice(hdr, &[0xFE, 0xFF, 0xFF, 0xFF, 0x89, 0xD3, 0x48, 0x89, 0xCE]).is_some()
                                {
                                    cands.push(fn_rva);
                                }
                            }
                        }
                    }
                }
            }
            cands.dedup();
            if cands.len() == 1 {
                audio_dev_reopen = Some(cands[0]);
            }
        }
    }

    // 10. audio_pipeline::tap::TapProducer::push (Phoenix 2.0 Stable / PTB / Canary)
    //     Uniquely identified by its 100ns timestamp overflow guard constant `0x013a92a305532618`
    //     preceded by `movzx eax, word ptr [rdi + ch_off]; test ax, ax` (`0f b7 47 <off> 66 85 c0`).
    let mut tap_hits: Vec<(usize, usize)> = Vec::new();
    let tap_magic = &[0x18, 0x26, 0x53, 0x05, 0xA3, 0x92, 0x3A, 0x01];
    pos = 0;
    while pos + tap_magic.len() <= text.len() {
        if let Some(rel) = find_subslice(&text[pos..], tap_magic) {
            let p = pos + rel;
            let lo = p.saturating_sub(0x70);
            let win = &text[lo..p];
            if let Some(ch_pos) = win.windows(7).position(|w| {
                w[0] == 0x0F
                    && w[1] == 0xB7
                    && (w[2] & 0xF8) == 0x40
                    && (0x10..=0x40).contains(&w[3])
                    && w[4] == 0x66
                    && w[5] == 0x85
                    && w[6] == 0xC0
            }) {
                let ch_off = win[ch_pos + 3] as usize;
                if let Some(fn_off) = walk_back_to_prologue(
                    text,
                    p,
                    0x220,
                    &[
                        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
                    ],
                ) {
                    tap_hits.push((text_rva + fn_off, ch_off));
                }
            }
            pos = p + tap_magic.len();
        } else {
            break;
        }
    }
    tap_hits.dedup_by_key(|x| x.0);
    let (tap_producer_push, tap_ch_off) = if tap_hits.len() == 1 {
        (Some(tap_hits[0].0), tap_hits[0].1)
    } else {
        (None, 0x20)
    };

    // 11. opus::Encoder::encode_float (unique caller of `opus_encode_float` on Phoenix 2.0)
    let mut raw_opus_encode_float = None;
    if let (Some(ef_rva), Some(pd)) = (opus_encode_float, pdata) {
        let mut ef_callers = Vec::new();
        for i in 0..text.len().saturating_sub(5) {
            if text[i] == 0xE8 {
                let rel = i32::from_le_bytes([text[i + 1], text[i + 2], text[i + 3], text[i + 4]]);
                let dst = (((text_rva + i) as isize)
                    .wrapping_add(5)
                    .wrapping_add(rel as isize)) as usize;
                if dst == ef_rva {
                    if let Some((fb, _)) = pdata_enclosing_function(pd, text_rva + i) {
                        ef_callers.push(fb);
                    }
                }
            }
        }
        ef_callers.sort_unstable();
        ef_callers.dedup();
        if ef_callers.len() == 1 {
            raw_opus_encode_float = Some(ef_callers[0]);
        }
    }

    // 12. OggOpusWriter::new (writes immediate `"OpusHead"` + version=1 + `[rdi+ch_off]`)
    let mut ogg_hits: Vec<(usize, usize)> = Vec::new();
    let opus_head_imm = b"OpusHead";
    let mut opos = 0usize;
    while opos + 0x70 <= text.len() {
        if let Some(rel) = find_subslice(&text[opos..], opus_head_imm) {
            let p = opos + rel;
            let win = &text[p + 8..(p + 0x78).min(text.len())];
            if let Some(vpos) = find_subslice(win, &[0xC6, 0x44, 0x30, 0x08, 0x01]) {
                let tail = &win[vpos + 5..(vpos + 0x28).min(win.len())];
                if let Some(cpos) = tail
                    .windows(4)
                    .position(|w| w[0] == 0x0F && w[1] == 0xB6 && (w[2] & 0xC7) == 0x47 && (0x20..=0x60).contains(&w[3]))
                {
                    let ch_off = tail[cpos + 3] as usize;
                    let fn_rva = pdata
                        .and_then(|pd| pdata_enclosing_function(pd, text_rva + p))
                        .map(|(fb, _)| fb);
                    if let Some(fb) = fn_rva {
                        ogg_hits.push((fb, ch_off));
                    }
                }
            }
            opos = p + opus_head_imm.len();
        } else {
            break;
        }
    }
    ogg_hits.dedup_by_key(|x| x.0);
    let (ogg_opus_writer_new, ogg_header_ch_off) = if ogg_hits.len() == 1 {
        (Some(ogg_hits[0].0), ogg_hits[0].1)
    } else {
        (None, 0x36)
    };

    // 13. audio_pipeline::create_tap (`ch * ms * 48`: `48 C1 E1 04 48 8D 14 49` near `41 83 F9 0B`)
    let mut ctap_hits = Vec::new();
    let mut cpos = 0usize;
    while cpos + 8 <= text.len() {
        if let Some(rel) = find_subslice(&text[cpos..], &[0x48, 0xC1, 0xE1, 0x04, 0x48, 0x8D, 0x14, 0x49]) {
            let p = cpos + rel;
            let lo = p.saturating_sub(0x30);
            if find_subslice(&text[lo..p], &[0x41, 0x83, 0xF9, 0x0B]).is_some() {
                if let Some((fb, _)) = pdata.and_then(|pd| pdata_enclosing_function(pd, text_rva + p)) {
                    ctap_hits.push(fb);
                }
            }
            cpos = p + 8;
        } else {
            break;
        }
    }
    ctap_hits.sort_unstable();
    ctap_hits.dedup();
    let create_tap = if ctap_hits.len() == 1 { Some(ctap_hits[0]) } else { None };

    // 14-16. Self-Mic Test Loopback: `mix_into_output`, `TapConsumer::read`, `mix_mono_to_stereo_const_gain`
    let mut mix_into_output = None;
    let mut tap_consumer_read = None;
    let mut tap_consumer_ch_off = 0x2cusize;
    let mut mix_mono_const_gain = None;
    let mut lb_sites: Vec<(usize, usize)> = Vec::new();
    let mut mpos = 0usize;
    while mpos + 32 <= text.len() {
        if let Some(rel) = find_subslice(&text[mpos..], &[0x48, 0xC7, 0x44, 0x24, 0x28, 0x01, 0x00, 0x00, 0x00]) {
            let p = mpos + rel;
            let lo = p.saturating_sub(0x90);
            if find_subslice(&text[lo..p], &[0x00, 0x00, 0xC0, 0x7F]).is_some() {
                if let Some((_, dst)) = find_first_call_in(text, text_rva, text_rva + p + 9, 28) {
                    lb_sites.push((p, dst));
                }
            }
            mpos = p + 9;
        } else {
            break;
        }
    }
    if lb_sites.len() == 1 {
        let (lb_p, mix_dst) = lb_sites[0];
        mix_into_output = Some(mix_dst);

        let scan_lo = lb_p.saturating_sub(0x140);
        let scan_hi = lb_p.saturating_sub(0x40);
        for k in scan_lo..scan_hi {
            if k + 8 <= text.len()
                && text[k] == 0xE8
                && text[k + 5] == 0x90
                && text[k + 6] == 0x84
                && text[k + 7] == 0xC0
            {
                let rel = i32::from_le_bytes([text[k + 1], text[k + 2], text[k + 3], text[k + 4]]);
                let dst = (((text_rva + k) as isize)
                    .wrapping_add(5)
                    .wrapping_add(rel as isize)) as usize;
                if let Some(body) = text_slice(text, text_rva, dst, 0x140) {
                    if let Some(ch_i) = body.windows(4).position(|w| {
                        w[0] == 0x0F && w[1] == 0xB7 && (w[2] & 0xF8) == 0x48 && (0x18..=0x48).contains(&w[3])
                    }) {
                        tap_consumer_read = Some(dst);
                        tap_consumer_ch_off = body[ch_i + 3] as usize;
                        break;
                    }
                }
            }
        }

        let jnp_lo = lb_p.saturating_sub(0xC0);
        for k in jnp_lo..scan_hi {
            if k + 6 <= text.len() && text[k] == 0x0F && text[k + 1] == 0x8B {
                let rel = i32::from_le_bytes([text[k + 2], text[k + 3], text[k + 4], text[k + 5]]);
                let tgt = (((text_rva + k) as isize)
                    .wrapping_add(6)
                    .wrapping_add(rel as isize)) as usize;
                if let Some((_, mc_dst)) = find_first_call_in(text, text_rva, tgt, 0x50) {
                    mix_mono_const_gain = Some(mc_dst);
                }
                break;
            }
        }
    }

    ResolvedStereo {
        opus_encoder_ctl,
        opus_encode_float,
        opus_encoder_create,
        opus_encoder_new,
        conn_set_codecs,
        voice_proc_configure,
        apm_process_capture,
        audio_dev_open,
        audio_dev_reopen,
        tap_producer_push,
        raw_opus_encoder_new,
        raw_opus_encode_float,
        ogg_opus_writer_new,
        create_tap,
        tap_consumer_read,
        mix_into_output,
        mix_mono_const_gain,
        capture_sr_off,
        capture_ch_off,
        tap_ch_off,
        tap_consumer_ch_off,
        ogg_header_ch_off,
        selection_stereo_off,
        raw_opus_st_off,
        raw_opus_ch_off,
    }
}

/// Minimum and maximum microphone gain boost in decibels.
pub const MIN_GAIN_DB: i16 = -12;
pub const MAX_GAIN_DB: i16 = 30;
pub const MIN_EQ_DB: i8 = -12;
pub const MAX_EQ_DB: i8 = 12;
pub const GATE_OFF_DB: i16 = -60;
pub const MAX_GATE_DB: i16 = -15;
pub const MAX_HAAS_MS: u8 = 20;
pub const MAX_PRESENCE_DB: u8 = 12;
pub const MAX_MID_BOOST_DB: u8 = 12;
pub const MIN_BASIQ_DB: i8 = -12;
pub const MAX_BASIQ_DB: i8 = 12;
pub const MIN_LOVEND_HZ: u8 = 45;
pub const MAX_LOVEND_HZ: u8 = 120;
pub const MAX_LOVEND_OUT: u8 = 150;
pub const MAX_WIDER_PCT: u8 = 200;
pub const MAX_WIDER_HAAS_MS: u8 = 25;
pub const MIN_PITCH_SEMI: i8 = -12;
pub const MAX_PITCH_SEMI: i8 = 12;
pub const MIN_PITCH_CENTS: i8 = -50;
pub const MAX_PITCH_CENTS: i8 = 50;
pub const MIN_CLEANGATE_THRESH_DB: i8 = -70;
pub const MAX_CLEANGATE_THRESH_DB: i8 = -10;
pub const MIN_CLEANGATE_RANGE_DB: i8 = -80;
pub const MAX_CLEANGATE_RANGE_DB: i8 = 0;
pub const MIN_CLEANGATE_REL_MS: u16 = 20;
pub const MAX_CLEANGATE_REL_MS: u16 = 400;
pub const MIN_CRYSTAL_KHZ: u8 = 4;
pub const MAX_CRYSTAL_KHZ: u8 = 12;
/// Unclamped Opus float gate-booster multiplier presets (`1x`, `2x`, `5x`, `10x`, `20x`).
pub const GATE_BOOST_PRESETS: [u8; 5] = [1, 2, 5, 10, 20];
/// Compact 4-button subset for Main tab (`1x`, `2x`, `5x`, `10x`).
pub const GATE_BOOST_MAIN_PRESETS: [u8; 4] = [1, 2, 5, 10];

/// Built-in native studio VST plugin replicas (zero external DLLs, lock-free real-time DSP).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltInPlugin {
    BasiQ = 0,
    LoVend = 1,
    Wider = 2,
    Panipulator = 3,
    PitchProof = 4,
    CleanGate = 5,
    Crystal = 6,
}

impl BuiltInPlugin {
    pub const ALL: [Self; 7] = [
        Self::BasiQ,
        Self::LoVend,
        Self::Wider,
        Self::Panipulator,
        Self::PitchProof,
        Self::CleanGate,
        Self::Crystal,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::BasiQ => "BasiQ",
            Self::LoVend => "LoVend",
            Self::Wider => "Wider",
            Self::Panipulator => "Panipulator",
            Self::PitchProof => "PitchProof",
            Self::CleanGate => "CleanGate",
            Self::Crystal => "Crystal",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::BasiQ => "BasiQ",
            Self::LoVend => "LoVend",
            Self::Wider => "Wider",
            Self::Panipulator => "Panip",
            Self::PitchProof => "Pitch",
            Self::CleanGate => "Gate",
            Self::Crystal => "Crystal",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::BasiQ => "Baxandall 3-Band EQ",
            Self::LoVend => "Sub-Bass Synth",
            Self::Wider => "Mono-Safe + Haas",
            Self::Panipulator => "Polarity & Pan",
            Self::PitchProof => "Granular Pitch",
            Self::CleanGate => "Noise Gate & Comp",
            Self::Crystal => "DeeCrystal Exciter",
        }
    }

    pub const fn is_enabled(self, cfg: &StereoConfig) -> bool {
        match self {
            Self::BasiQ => cfg.basiq_enabled,
            Self::LoVend => cfg.lovend_enabled,
            Self::Wider => cfg.wider_enabled,
            Self::Panipulator => cfg.panip_enabled,
            Self::PitchProof => cfg.pitch_enabled,
            Self::CleanGate => cfg.cgate_enabled,
            Self::Crystal => cfg.crystal_enabled,
        }
    }

    pub fn set_enabled(self, cfg: &mut StereoConfig, on: bool) {
        match self {
            Self::BasiQ => cfg.basiq_enabled = on,
            Self::LoVend => cfg.lovend_enabled = on,
            Self::Wider => cfg.wider_enabled = on,
            Self::Panipulator => cfg.panip_enabled = on,
            Self::PitchProof => cfg.pitch_enabled = on,
            Self::CleanGate => cfg.cgate_enabled = on,
            Self::Crystal => cfg.crystal_enabled = on,
        }
    }
}

/// Routing modes for the built-in `Panipulator` stereo/polarity plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanipulatorMode {
    Stereo = 0,
    Mono = 1,
    Swap = 2,
    Left = 3,
    Right = 4,
    Side = 5,
}

impl PanipulatorMode {
    pub const ALL: [Self; 6] = [
        Self::Stereo,
        Self::Mono,
        Self::Swap,
        Self::Left,
        Self::Right,
        Self::Side,
    ];

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Mono,
            2 => Self::Swap,
            3 => Self::Left,
            4 => Self::Right,
            5 => Self::Side,
            _ => Self::Stereo,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Stereo => "Stereo",
            Self::Mono => "Mono",
            Self::Swap => "Swap L/R",
            Self::Left => "Left Only",
            Self::Right => "Right Only",
            Self::Side => "Side (L-R)",
        }
    }
}

/// Snapshot of user settings before engaging 1-click **ULTRA LOUD** mode,
/// allowing instant lossless restoration when toggled back off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UltraLoudSnapshot {
    pub gain_db: i16,
    pub hard_clip: bool,
    pub gate_boost_x: u8,
    pub loudmic_enabled: bool,
    pub loud_maximizer: bool,
    pub loud_max_amount: u8,
    pub loud_ott: bool,
    pub loud_ott_amount: u8,
    pub loud_presence: bool,
    pub loud_presence_db: u8,
    pub loud_saturator: bool,
    pub loud_sat_drive: u8,
    pub loud_mid_boost: bool,
    pub loud_mid_boost_db: u8,
    pub loud_raw_apm: bool,
    pub loud_ear_focus: bool,
    pub loud_ear_focus_amt: u8,
    pub basiq_enabled: bool,
    pub basiq_low: i8,
    pub basiq_mid: i8,
    pub basiq_high: i8,
    pub basiq_level: i8,
    pub wider_enabled: bool,
    pub wider_amount: u8,
}

impl UltraLoudSnapshot {
    pub fn capture(cfg: &StereoConfig) -> Self {
        Self {
            gain_db: cfg.gain_db,
            hard_clip: cfg.hard_clip,
            gate_boost_x: cfg.gate_boost_x,
            loudmic_enabled: cfg.loudmic_enabled,
            loud_maximizer: cfg.loud_maximizer,
            loud_max_amount: cfg.loud_max_amount,
            loud_ott: cfg.loud_ott,
            loud_ott_amount: cfg.loud_ott_amount,
            loud_presence: cfg.loud_presence,
            loud_presence_db: cfg.loud_presence_db,
            loud_saturator: cfg.loud_saturator,
            loud_sat_drive: cfg.loud_sat_drive,
            loud_mid_boost: cfg.loud_mid_boost,
            loud_mid_boost_db: cfg.loud_mid_boost_db,
            loud_raw_apm: cfg.loud_raw_apm,
            loud_ear_focus: cfg.loud_ear_focus,
            loud_ear_focus_amt: cfg.loud_ear_focus_amt,
            basiq_enabled: cfg.basiq_enabled,
            basiq_low: cfg.basiq_low,
            basiq_mid: cfg.basiq_mid,
            basiq_high: cfg.basiq_high,
            basiq_level: cfg.basiq_level,
            wider_enabled: cfg.wider_enabled,
            wider_amount: cfg.wider_amount,
        }
    }

    pub fn restore(&self, cfg: &mut StereoConfig) {
        cfg.gain_db = self.gain_db;
        cfg.hard_clip = self.hard_clip;
        cfg.gate_boost_x = self.gate_boost_x;
        cfg.loudmic_enabled = self.loudmic_enabled;
        cfg.loud_maximizer = self.loud_maximizer;
        cfg.loud_max_amount = self.loud_max_amount;
        cfg.loud_ott = self.loud_ott;
        cfg.loud_ott_amount = self.loud_ott_amount;
        cfg.loud_presence = self.loud_presence;
        cfg.loud_presence_db = self.loud_presence_db;
        cfg.loud_saturator = self.loud_saturator;
        cfg.loud_sat_drive = self.loud_sat_drive;
        cfg.loud_mid_boost = self.loud_mid_boost;
        cfg.loud_mid_boost_db = self.loud_mid_boost_db;
        cfg.loud_raw_apm = self.loud_raw_apm;
        cfg.loud_ear_focus = self.loud_ear_focus;
        cfg.loud_ear_focus_amt = self.loud_ear_focus_amt;
        cfg.basiq_enabled = self.basiq_enabled;
        cfg.basiq_low = self.basiq_low;
        cfg.basiq_mid = self.basiq_mid;
        cfg.basiq_high = self.basiq_high;
        cfg.basiq_level = self.basiq_level;
        cfg.wider_enabled = self.wider_enabled;
        cfg.wider_amount = self.wider_amount;
    }

    /// Engages 1-click **ULTRA LOUD** overtalk preset:
    /// Overdrive LOUD chain + 2–5 kHz Ear Focus (85%) + BasiQ LoudMid + Wider 125% + 10x Gate Boost.
    pub fn apply_ultra_loud(cfg: &mut StereoConfig) {
        LoudMicProfile::Overdrive.apply_to(cfg);
        cfg.gain_db = 24;
        cfg.hard_clip = true;
        cfg.gate_boost_x = 10;
        cfg.loud_ear_focus = true;
        cfg.loud_ear_focus_amt = 85;
        cfg.basiq_enabled = true;
        cfg.basiq_low = -4;
        cfg.basiq_mid = 10;
        cfg.basiq_high = 6;
        cfg.basiq_level = 8;
        cfg.wider_enabled = true;
        cfg.wider_amount = 125;
    }
}

#[inline]
pub fn normalize_gate_boost_x(v: u8) -> u8 {
    match v {
        0 | 1 => 1,
        2 | 3 => 2,
        4..=7 => 5,
        8..=14 => 10,
        _ => 20,
    }
}

/// Dedicated 1-click profiles for the LoudMic tab (only modifies LoudMic settings,
/// never touches Main/DSP tab EQ, stereo width, balance, Haas, or noise gate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoudMicProfile {
    Off,
    Broadcast,
    Punch,
    Overdrive,
}

impl LoudMicProfile {
    pub const ALL: [Self; 4] = [Self::Off, Self::Broadcast, Self::Punch, Self::Overdrive];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Broadcast => "Broadcast",
            Self::Punch => "Punch",
            Self::Overdrive => "Overdrive",
        }
    }

    pub fn apply_to(self, cfg: &mut StereoConfig) {
        match self {
            Self::Off => {
                cfg.loudmic_enabled = false;
                cfg.loud_maximizer = true;
                cfg.loud_max_amount = 65;
                cfg.loud_ott = true;
                cfg.loud_ott_amount = 50;
                cfg.loud_presence = true;
                cfg.loud_presence_db = 5;
                cfg.loud_saturator = true;
                cfg.loud_sat_drive = 35;
                cfg.loud_mid_boost = false;
                cfg.loud_mid_boost_db = 3;
                cfg.loud_raw_apm = true;
                cfg.loud_ear_focus = false;
                cfg.loud_ear_focus_amt = 75;
                cfg.gate_boost_x = 1;
            }
            Self::Broadcast => {
                cfg.loudmic_enabled = true;
                cfg.loud_maximizer = true;
                cfg.loud_max_amount = 65;
                cfg.loud_ott = true;
                cfg.loud_ott_amount = 50;
                cfg.loud_presence = true;
                cfg.loud_presence_db = 5;
                cfg.loud_saturator = true;
                cfg.loud_sat_drive = 25;
                cfg.loud_mid_boost = true;
                cfg.loud_mid_boost_db = 2;
                cfg.loud_raw_apm = true;
                cfg.loud_ear_focus = false;
                cfg.loud_ear_focus_amt = 50;
                cfg.gate_boost_x = 1;
            }
            Self::Punch => {
                cfg.loudmic_enabled = true;
                cfg.loud_maximizer = true;
                cfg.loud_max_amount = 85;
                cfg.loud_ott = true;
                cfg.loud_ott_amount = 75;
                cfg.loud_presence = true;
                cfg.loud_presence_db = 7;
                cfg.loud_saturator = true;
                cfg.loud_sat_drive = 60;
                cfg.loud_mid_boost = true;
                cfg.loud_mid_boost_db = 4;
                cfg.loud_raw_apm = true;
                cfg.loud_ear_focus = true;
                cfg.loud_ear_focus_amt = 60;
                cfg.gate_boost_x = 5;
            }
            Self::Overdrive => {
                cfg.loudmic_enabled = true;
                cfg.loud_maximizer = true;
                cfg.loud_max_amount = 100;
                cfg.loud_ott = true;
                cfg.loud_ott_amount = 90;
                cfg.loud_presence = true;
                cfg.loud_presence_db = 9;
                cfg.loud_saturator = true;
                cfg.loud_sat_drive = 100;
                cfg.loud_mid_boost = true;
                cfg.loud_mid_boost_db = 6;
                cfg.loud_raw_apm = true;
                cfg.loud_ear_focus = true;
                cfg.loud_ear_focus_amt = 85;
                cfg.gate_boost_x = 10;
            }
        }
    }

    pub fn detect(cfg: &StereoConfig) -> Option<Self> {
        if !cfg.loudmic_enabled && cfg.gate_boost_x <= 1 {
            return Some(Self::Off);
        }
        for p in [Self::Broadcast, Self::Punch, Self::Overdrive] {
            let mut probe = cfg.clone();
            p.apply_to(&mut probe);
            if probe.loudmic_enabled == cfg.loudmic_enabled
                && probe.loud_maximizer == cfg.loud_maximizer
                && probe.loud_max_amount == cfg.loud_max_amount
                && probe.loud_ott == cfg.loud_ott
                && probe.loud_ott_amount == cfg.loud_ott_amount
                && probe.loud_presence == cfg.loud_presence
                && probe.loud_presence_db == cfg.loud_presence_db
                && probe.loud_saturator == cfg.loud_saturator
                && probe.loud_sat_drive == cfg.loud_sat_drive
                && probe.loud_mid_boost == cfg.loud_mid_boost
                && probe.loud_mid_boost_db == cfg.loud_mid_boost_db
                && probe.loud_raw_apm == cfg.loud_raw_apm
                && probe.loud_ear_focus == cfg.loud_ear_focus
                && probe.loud_ear_focus_amt == cfg.loud_ear_focus_amt
                && probe.gate_boost_x == cfg.gate_boost_x
            {
                return Some(p);
            }
        }
        None
    }
}

/// Built-in 1-click DSP profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioProfile {
    Clean,
    Vocal,
    Music,
    Boost,
}

impl AudioProfile {
    pub const ALL: [AudioProfile; 4] = [
        AudioProfile::Clean,
        AudioProfile::Vocal,
        AudioProfile::Music,
        AudioProfile::Boost,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Vocal => "Vocal",
            Self::Music => "Music",
            Self::Boost => "Boost",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Clean => Self::Vocal,
            Self::Vocal => Self::Music,
            Self::Music => Self::Boost,
            Self::Boost => Self::Clean,
        }
    }

    pub fn apply_to(self, cfg: &mut StereoConfig) {
        match self {
            Self::Clean => {
                cfg.gain_db = 0;
                cfg.stereo_width = 100;
                cfg.balance = 0;
                cfg.swap_lr = false;
                cfg.haas_ms = 0;
                cfg.eq_bass_db = 0;
                cfg.eq_mid_db = 0;
                cfg.eq_treble_db = 0;
                cfg.hpf_enabled = false;
                cfg.gate_db = GATE_OFF_DB;
                cfg.compressor = false;
                cfg.hard_clip = false;
                cfg.gate_boost_x = 1;
            }
            Self::Vocal => {
                cfg.gain_db = 3;
                cfg.stereo_width = 115;
                cfg.balance = 0;
                cfg.swap_lr = false;
                cfg.haas_ms = 0;
                cfg.eq_bass_db = 2;
                cfg.eq_mid_db = 1;
                cfg.eq_treble_db = 3;
                cfg.hpf_enabled = true;
                cfg.gate_db = -42;
                cfg.compressor = true;
                cfg.hard_clip = false;
                cfg.gate_boost_x = 1;
            }
            Self::Music => {
                cfg.gain_db = 0;
                cfg.stereo_width = 135;
                cfg.balance = 0;
                cfg.swap_lr = false;
                cfg.haas_ms = 0;
                cfg.eq_bass_db = 3;
                cfg.eq_mid_db = 0;
                cfg.eq_treble_db = 2;
                cfg.hpf_enabled = false;
                cfg.gate_db = GATE_OFF_DB;
                cfg.compressor = false;
                cfg.hard_clip = false;
                cfg.gate_boost_x = 1;
            }
            Self::Boost => {
                cfg.gain_db = 18;
                cfg.stereo_width = 140;
                cfg.balance = 0;
                cfg.swap_lr = false;
                cfg.haas_ms = 0;
                cfg.eq_bass_db = 6;
                cfg.eq_mid_db = 2;
                cfg.eq_treble_db = 3;
                cfg.hpf_enabled = false;
                cfg.gate_db = GATE_OFF_DB;
                cfg.compressor = true;
                cfg.hard_clip = true;
                cfg.gate_boost_x = 1;
            }
        }
    }

    pub fn detect(cfg: &StereoConfig) -> Option<Self> {
        for p in Self::ALL {
            let mut probe = cfg.clone();
            p.apply_to(&mut probe);
            if probe.gain_db == cfg.gain_db
                && probe.stereo_width == cfg.stereo_width
                && probe.balance == cfg.balance
                && probe.swap_lr == cfg.swap_lr
                && probe.haas_ms == cfg.haas_ms
                && probe.eq_bass_db == cfg.eq_bass_db
                && probe.eq_mid_db == cfg.eq_mid_db
                && probe.eq_treble_db == cfg.eq_treble_db
                && probe.hpf_enabled == cfg.hpf_enabled
                && probe.gate_db == cfg.gate_db
                && probe.compressor == cfg.compressor
                && probe.hard_clip == cfg.hard_clip
                && probe.gate_boost_x == cfg.gate_boost_x
            {
                return Some(p);
            }
        }
        None
    }
}

/// Selectable overlay UI visual themes (persisted in `phoenix_stereo.ini` as `ui_theme`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UiTheme {
    /// 01 · Discord Mana Native (default)
    #[default]
    Mana,
    /// 02 · Teenage Engineering Field OLED
    FieldOled,
    /// 04 · 19" Analog VU Rack
    AnalogVu,
    /// 18 · Hi-Fi Desktop DAC / OLED (Rotary)
    DacOled,
    /// 04+ · 19" Analog VU Rack with Rotary Potentiometer
    AnalogRotary,
}

impl UiTheme {
    pub const ALL: [Self; 5] = [
        Self::Mana,
        Self::FieldOled,
        Self::AnalogVu,
        Self::DacOled,
        Self::AnalogRotary,
    ];

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Mana => "mana",
            Self::FieldOled => "field",
            Self::AnalogVu => "rack",
            Self::DacOled => "dac",
            Self::AnalogRotary => "rack_rotary",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mana" | "01" | "1" | "discord" | "default" => Some(Self::Mana),
            "field" | "oled" | "02" | "2" | "field_oled" => Some(Self::FieldOled),
            "rack" | "vu" | "04" | "4" | "analog" | "analog_vu" => Some(Self::AnalogVu),
            "dac" | "18" | "dac_oled" | "monolith" => Some(Self::DacOled),
            "rack_rotary" | "vu_rotary" | "analog_rotary" | "rotary" | "04r" => {
                Some(Self::AnalogRotary)
            }
            _ => None,
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Mana => "Mana",
            Self::FieldOled => "OLED",
            Self::AnalogVu => "VU",
            Self::DacOled => "DAC",
            Self::AnalogRotary => "VU+Rot",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mana => "Discord Mana",
            Self::FieldOled => "Field OLED",
            Self::AnalogVu => "Analog VU Rack",
            Self::DacOled => "DAC OLED",
            Self::AnalogRotary => "VU Rack Rotary",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Mana => Self::FieldOled,
            Self::FieldOled => Self::AnalogVu,
            Self::AnalogVu => Self::DacOled,
            Self::DacOled => Self::AnalogRotary,
            Self::AnalogRotary => Self::Mana,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Mana => Self::AnalogRotary,
            Self::FieldOled => Self::Mana,
            Self::AnalogVu => Self::FieldOled,
            Self::DacOled => Self::AnalogVu,
            Self::AnalogRotary => Self::DacOled,
        }
    }

    #[inline]
    pub const fn uses_rotary(self) -> bool {
        matches!(self, Self::DacOled | Self::AnalogRotary)
    }

    #[inline]
    pub const fn uses_analog_vu(self) -> bool {
        matches!(self, Self::AnalogVu | Self::AnalogRotary)
    }
}

/// Runtime audio, DSP & overlay UI settings persisted in `phoenix_stereo.ini`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StereoConfig {
    pub enabled: bool,
    /// Target Opus bitrate in kbps for voice calls: `0` = Auto (follow Discord channel slider),
    /// otherwise manual `64..=510` (default `320`).
    pub bitrate_kbps: u16,
    /// Built-in microphone volume boost/cut in dB (-12..=+30, default 0 dB).
    pub gain_db: i16,
    /// Remembered gain level (legacy INI field, kept for backward config compatibility).
    pub boost_hotkey_db: i16,
    /// Mid/Side stereo width in percent (0 = mono, 100 = normal, 200 = extra wide).
    pub stereo_width: u16,
    /// L/R pan balance (-100 = full left, 0 = center, +100 = full right).
    pub balance: i16,
    /// Swap left and right audio channels.
    pub swap_lr: bool,
    /// Haas mono-to-stereo delay in milliseconds (0 = off, 1..=20 ms).
    pub haas_ms: u8,
    /// 3-band EQ low shelf (120 Hz) in dB (-12..=+12).
    pub eq_bass_db: i8,
    /// 3-band EQ peaking mid (1200 Hz) in dB (-12..=+12).
    pub eq_mid_db: i8,
    /// 3-band EQ high shelf (6000 Hz) in dB (-12..=+12).
    pub eq_treble_db: i8,
    /// 80 Hz 2nd-order Butterworth high-pass filter (removes mic rumble).
    pub hpf_enabled: bool,
    /// Noise gate threshold in dBFS (-60 = off, -55..=-15 dB active).
    pub gate_db: i16,
    /// Smooth 3:1 voice compressor before final gain/limiter stage.
    pub compressor: bool,
    /// Limiter mode: false = smooth soft tanh limiter, true = hard-clip overdrive.
    pub hard_clip: bool,
    /// Unclamped Opus float gate-boost multiplier (`1`, `2`, `5`, `10`, or `20`; default `1`).
    pub gate_boost_x: u8,
    /// Master enable for the dedicated LoudMic processing engine.
    pub loudmic_enabled: bool,
    /// Fast brickwall loudness maximizer (crest-factor crushing + upward lift).
    pub loud_maximizer: bool,
    /// Maximizer drive/intensity (`0..=100%`).
    pub loud_max_amount: u8,
    /// 3-band OTT multi-band compressor (Low <200 Hz · Mid 200-3k · High >3k).
    pub loud_ott: bool,
    /// 3-band OTT wet/depth (`0..=100%`).
    pub loud_ott_amount: u8,
    /// Tight 110 Hz HPF + Fletcher-Munson 3.2 kHz vocal presence boost.
    pub loud_presence: bool,
    /// 3.2 kHz presence boost in dB (`0..=12`).
    pub loud_presence_db: u8,
    /// Asymmetric soft-tube harmonic saturator before limiting.
    pub loud_saturator: bool,
    /// Harmonic saturation drive (`0..=100%`).
    pub loud_sat_drive: u8,
    /// Independent Mid-channel center punch boost (preserves Side stereo width).
    pub loud_mid_boost: bool,
    /// Mid-channel boost in dB (`0..=12`).
    pub loud_mid_boost_db: u8,
    /// Raw pre-APM bypass (restores raw capture PCM so Discord APM/AGC never ducks loudness).
    pub loud_raw_apm: bool,
    /// Psychoacoustic 2–5 kHz overtalk ear-focus + anti-fizz filter (`220 Hz` HPF + `3.3 kHz` peak + `6.8 kHz` LPF).
    pub loud_ear_focus: bool,
    /// Ear-focus intensity (`0..=100%`).
    pub loud_ear_focus_amt: u8,
    // --- Built-In Virtual Studio Plugins (BasiQ, LoVend, Wider, Panipulator, PitchProof) ---
    /// BasiQ: 3-Band Baxandall EQ + Output Level.
    pub basiq_enabled: bool,
    pub basiq_low: i8,
    pub basiq_mid: i8,
    pub basiq_high: i8,
    pub basiq_level: i8,
    /// LoVend: Sub-Bass harmonic synthesizer (`boost 0..=100%`, `freq 45..=120 Hz`, `output 0..=150%`).
    pub lovend_enabled: bool,
    pub lovend_boost: u8,
    pub lovend_freq_hz: u8,
    pub lovend_output: u8,
    /// Wider: Infected Mushroom-style phase-safe mono-compatible stereo widener (`0..=200%`)
    /// plus integrated Haas stereo delay (`0..=25 ms`, 0 = 100% mono-compatible).
    pub wider_enabled: bool,
    pub wider_amount: u8,
    pub wider_haas_ms: u8,
    /// Panipulator: Stereo routing (`0..=5`), L/R polarity flip, and constant-power pan (`-100..=+100`).
    pub panip_enabled: bool,
    pub panip_mode: u8,
    pub panip_flip_l: bool,
    pub panip_flip_r: bool,
    pub panip_pan: i8,
    /// PitchProof: Real-time granular pitch shifter & harmonizer (`-12..=+12` st, `blend 0..=100%`, `detune -50..=+50` cents).
    pub pitch_enabled: bool,
    pub pitch_semitones: i8,
    pub pitch_blend: u8,
    pub pitch_detune_cents: i8,
    /// CleanGate: Transparent hysteresis noise gate (zero voice degradation) + soft-knee opto compressor.
    pub cgate_enabled: bool,
    pub cgate_thresh_db: i8,
    pub cgate_range_db: i8,
    pub cgate_release_ms: u16,
    pub cgate_comp_pct: u8,
    pub cgate_hpf: bool,
    /// Crystal: DOTEC-AUDIO DeeCrystal-style clean high-frequency presence/air exciter with dynamic de-harsher.
    pub crystal_enabled: bool,
    pub crystal_amount: u8,
    pub crystal_freq_khz: u8,
    pub crystal_deharsh: u8,
    pub crystal_hpf: bool,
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
    /// Enable true 48 kHz 2ch stereo in Discord Settings -> Voice & Video -> Mic Test.
    pub mic_test_stereo: bool,
    /// Enable true 48 kHz 2ch stereo Ogg/Opus recording for Voice Messages.
    pub voice_msg_stereo: bool,
    /// Target Opus bitrate in kbps for Stereo Voice Messages (64..=510, default 128).
    pub voice_msg_bitrate_kbps: u16,
    /// Enable the native docked overlay UI inside Discord Phoenix.
    pub ui_enabled: bool,
    /// Start the overlay UI collapsed to a compact status pill.
    pub ui_minimized: bool,
    /// Overlay UI visual design/theme (`mana`, `field`, `rack`, `dac`, `rack_rotary`).
    pub ui_theme: UiTheme,
    /// Dock offset relative to Discord Phoenix client bottom-left (pixels at 96 DPI).
    pub ui_offset_x: i32,
    pub ui_offset_y: i32,
    /// Last dismissed remote announcement ID (persisted so dismissed banners stay hidden until ID changes).
    pub dismissed_announcement_id: String,
    /// Log periodic per-frame PCM/Opus diagnostics every ~3s.
    pub verbose_stats: bool,
}

impl Default for StereoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bitrate_kbps: opus::DEFAULT_BITRATE_KBPS,
            gain_db: 0,
            boost_hotkey_db: 12,
            stereo_width: 100,
            balance: 0,
            swap_lr: false,
            haas_ms: 0,
            eq_bass_db: 0,
            eq_mid_db: 0,
            eq_treble_db: 0,
            hpf_enabled: false,
            gate_db: GATE_OFF_DB,
            compressor: false,
            hard_clip: false,
            gate_boost_x: 1,
            loudmic_enabled: false,
            loud_maximizer: true,
            loud_max_amount: 65,
            loud_ott: true,
            loud_ott_amount: 50,
            loud_presence: true,
            loud_presence_db: 5,
            loud_saturator: true,
            loud_sat_drive: 35,
            loud_mid_boost: false,
            loud_mid_boost_db: 3,
            loud_raw_apm: true,
            loud_ear_focus: false,
            loud_ear_focus_amt: 75,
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
            cbr: true,
            force_celt: true,
            music_signal: true,
            fullband: true,
            disable_dtx: true,
            complexity: 8,
            lsb_depth: 24,
            apm_stereo_guard: true,
            mic_test_stereo: true,
            voice_msg_stereo: true,
            voice_msg_bitrate_kbps: 128,
            ui_enabled: true,
            ui_minimized: true,
            ui_theme: UiTheme::Mana,
            ui_offset_x: 12,
            ui_offset_y: 86,
            dismissed_announcement_id: String::new(),
            verbose_stats: false,
        }
    }
}

impl StereoConfig {
    pub fn to_ini(&self) -> String {
        format!(
            "# Discord Phoenix Stereo Configuration (by 99f9 - https://github.com/99f9)\n\
             # bitrate_kbps: 0 = Auto (follow Discord channel slider), or 64..=510 (default 320)\n\
             enabled={}\n\
             bitrate_kbps={}\n\
             gain_db={}\n\
             boost_hotkey_db={}\n\
             stereo_width={}\n\
             balance={}\n\
             swap_lr={}\n\
             haas_ms={}\n\
             eq_bass_db={}\n\
             eq_mid_db={}\n\
             eq_treble_db={}\n\
             hpf_enabled={}\n\
             gate_db={}\n\
             compressor={}\n\
             hard_clip={}\n\
             gate_boost_x={}\n\
             loudmic_enabled={}\n\
             loud_maximizer={}\n\
             loud_max_amount={}\n\
             loud_ott={}\n\
             loud_ott_amount={}\n\
             loud_presence={}\n\
             loud_presence_db={}\n\
             loud_saturator={}\n\
             loud_sat_drive={}\n\
             loud_mid_boost={}\n\
             loud_mid_boost_db={}\n\
             loud_raw_apm={}\n\
             loud_ear_focus={}\n\
             loud_ear_focus_amt={}\n\
             basiq_enabled={}\n\
             basiq_low={}\n\
             basiq_mid={}\n\
             basiq_high={}\n\
             basiq_level={}\n\
             lovend_enabled={}\n\
             lovend_boost={}\n\
             lovend_freq_hz={}\n\
             lovend_output={}\n\
             wider_enabled={}\n\
             wider_amount={}\n\
             wider_haas_ms={}\n\
             panip_enabled={}\n\
             panip_mode={}\n\
             panip_flip_l={}\n\
             panip_flip_r={}\n\
             panip_pan={}\n\
             pitch_enabled={}\n\
             pitch_semitones={}\n\
             pitch_blend={}\n\
             pitch_detune_cents={}\n\
             cgate_enabled={}\n\
             cgate_thresh_db={}\n\
             cgate_range_db={}\n\
             cgate_release_ms={}\n\
             cgate_comp_pct={}\n\
             cgate_hpf={}\n\
             crystal_enabled={}\n\
             crystal_amount={}\n\
             crystal_freq_khz={}\n\
             crystal_deharsh={}\n\
             crystal_hpf={}\n\
             cbr={}\n\
             force_celt={}\n\
             music_signal={}\n\
             fullband={}\n\
             disable_dtx={}\n\
             complexity={}\n\
             lsb_depth={}\n\
             apm_stereo_guard={}\n\
             mic_test_stereo={}\n\
             voice_msg_stereo={}\n\
             voice_msg_bitrate_kbps={}\n\
             ui_enabled={}\n\
             ui_minimized={}\n\
             ui_theme={}\n\
             ui_offset_x={}\n\
             ui_offset_y={}\n\
             dismissed_announcement_id={}\n\
             verbose_stats={}\n",
            self.enabled,
            if self.bitrate_kbps == 0 {
                0
            } else {
                self.bitrate_kbps.clamp(64, opus::MAX_BITRATE_KBPS)
            },
            self.gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB),
            self.boost_hotkey_db.clamp(1, MAX_GAIN_DB),
            self.stereo_width.min(200),
            self.balance.clamp(-100, 100),
            self.swap_lr,
            self.haas_ms.min(MAX_HAAS_MS),
            self.eq_bass_db.clamp(MIN_EQ_DB, MAX_EQ_DB),
            self.eq_mid_db.clamp(MIN_EQ_DB, MAX_EQ_DB),
            self.eq_treble_db.clamp(MIN_EQ_DB, MAX_EQ_DB),
            self.hpf_enabled,
            self.gate_db.clamp(GATE_OFF_DB, MAX_GATE_DB),
            self.compressor,
            self.hard_clip,
            normalize_gate_boost_x(self.gate_boost_x),
            self.loudmic_enabled,
            self.loud_maximizer,
            self.loud_max_amount.min(100),
            self.loud_ott,
            self.loud_ott_amount.min(100),
            self.loud_presence,
            self.loud_presence_db.min(MAX_PRESENCE_DB),
            self.loud_saturator,
            self.loud_sat_drive.min(100),
            self.loud_mid_boost,
            self.loud_mid_boost_db.min(MAX_MID_BOOST_DB),
            self.loud_raw_apm,
            self.loud_ear_focus,
            self.loud_ear_focus_amt.min(100),
            self.basiq_enabled,
            self.basiq_low.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            self.basiq_mid.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            self.basiq_high.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            self.basiq_level.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB),
            self.lovend_enabled,
            self.lovend_boost.min(100),
            self.lovend_freq_hz.clamp(MIN_LOVEND_HZ, MAX_LOVEND_HZ),
            self.lovend_output.min(MAX_LOVEND_OUT),
            self.wider_enabled,
            self.wider_amount.min(MAX_WIDER_PCT),
            self.wider_haas_ms.min(MAX_WIDER_HAAS_MS),
            self.panip_enabled,
            self.panip_mode.min(5),
            self.panip_flip_l,
            self.panip_flip_r,
            self.panip_pan.clamp(-100, 100),
            self.pitch_enabled,
            self.pitch_semitones.clamp(MIN_PITCH_SEMI, MAX_PITCH_SEMI),
            self.pitch_blend.min(100),
            self.pitch_detune_cents.clamp(MIN_PITCH_CENTS, MAX_PITCH_CENTS),
            self.cgate_enabled,
            self.cgate_thresh_db.clamp(MIN_CLEANGATE_THRESH_DB, MAX_CLEANGATE_THRESH_DB),
            self.cgate_range_db.clamp(MIN_CLEANGATE_RANGE_DB, MAX_CLEANGATE_RANGE_DB),
            self.cgate_release_ms.clamp(MIN_CLEANGATE_REL_MS, MAX_CLEANGATE_REL_MS),
            self.cgate_comp_pct.min(100),
            self.cgate_hpf,
            self.crystal_enabled,
            self.crystal_amount.min(100),
            self.crystal_freq_khz.clamp(MIN_CRYSTAL_KHZ, MAX_CRYSTAL_KHZ),
            self.crystal_deharsh.min(100),
            self.crystal_hpf,
            self.cbr,
            self.force_celt,
            self.music_signal,
            self.fullband,
            self.disable_dtx,
            self.complexity,
            self.lsb_depth,
            self.apm_stereo_guard,
            self.mic_test_stereo,
            self.voice_msg_stereo,
            self.voice_msg_bitrate_kbps.clamp(64, 510),
            self.ui_enabled,
            self.ui_minimized,
            self.ui_theme.as_key(),
            self.ui_offset_x,
            self.ui_offset_y,
            self.dismissed_announcement_id.trim(),
            self.verbose_stats,
        )
    }

    pub fn from_ini(text: &str) -> Self {
        let text = text.trim_start_matches('\u{feff}');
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
                    "bitrate_kbps" => {
                        if val.eq_ignore_ascii_case("auto") {
                            cfg.bitrate_kbps = 0;
                        } else if let Ok(n) = val.parse::<u16>() {
                            cfg.bitrate_kbps = if n == 0 {
                                0
                            } else {
                                n.clamp(64, opus::MAX_BITRATE_KBPS)
                            };
                        }
                    }
                    "gain_db" => {
                        if let Ok(n) = val.parse::<i16>() {
                            cfg.gain_db = n.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                        }
                    }
                    "boost_hotkey_db" => {
                        if let Ok(n) = val.parse::<i16>() {
                            cfg.boost_hotkey_db = n.clamp(1, MAX_GAIN_DB);
                        }
                    }
                    "stereo_width" => {
                        if let Ok(n) = val.parse::<u16>() {
                            cfg.stereo_width = n.min(200);
                        }
                    }
                    "balance" => {
                        if let Ok(n) = val.parse::<i16>() {
                            cfg.balance = n.clamp(-100, 100);
                        }
                    }
                    "swap_lr" => cfg.swap_lr = as_bool,
                    "haas_ms" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.haas_ms = n.min(MAX_HAAS_MS);
                        }
                    }
                    "eq_bass_db" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.eq_bass_db = n.clamp(MIN_EQ_DB, MAX_EQ_DB);
                        }
                    }
                    "eq_mid_db" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.eq_mid_db = n.clamp(MIN_EQ_DB, MAX_EQ_DB);
                        }
                    }
                    "eq_treble_db" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.eq_treble_db = n.clamp(MIN_EQ_DB, MAX_EQ_DB);
                        }
                    }
                    "hpf_enabled" => cfg.hpf_enabled = as_bool,
                    "gate_db" => {
                        if let Ok(n) = val.parse::<i16>() {
                            cfg.gate_db = n.clamp(GATE_OFF_DB, MAX_GATE_DB);
                        }
                    }
                    "compressor" => cfg.compressor = as_bool,
                    "hard_clip" => cfg.hard_clip = as_bool,
                    "gate_boost_x" => {
                        let clean = val.trim_end_matches(['x', 'X']);
                        if let Ok(n) = clean.parse::<u8>() {
                            cfg.gate_boost_x = normalize_gate_boost_x(n);
                        }
                    }
                    "loudmic_enabled" => cfg.loudmic_enabled = as_bool,
                    "loud_maximizer" => cfg.loud_maximizer = as_bool,
                    "loud_max_amount" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.loud_max_amount = n.min(100);
                        }
                    }
                    "loud_ott" => cfg.loud_ott = as_bool,
                    "loud_ott_amount" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.loud_ott_amount = n.min(100);
                        }
                    }
                    "loud_presence" => cfg.loud_presence = as_bool,
                    "loud_presence_db" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.loud_presence_db = n.min(MAX_PRESENCE_DB);
                        }
                    }
                    "loud_saturator" => cfg.loud_saturator = as_bool,
                    "loud_sat_drive" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.loud_sat_drive = n.min(100);
                        }
                    }
                    "loud_mid_boost" => cfg.loud_mid_boost = as_bool,
                    "loud_mid_boost_db" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.loud_mid_boost_db = n.min(MAX_MID_BOOST_DB);
                        }
                    }
                    "loud_raw_apm" => cfg.loud_raw_apm = as_bool,
                    "loud_ear_focus" => cfg.loud_ear_focus = as_bool,
                    "loud_ear_focus_amt" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.loud_ear_focus_amt = n.min(100);
                        }
                    }
                    "basiq_enabled" => cfg.basiq_enabled = as_bool,
                    "basiq_low" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.basiq_low = n.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB);
                        }
                    }
                    "basiq_mid" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.basiq_mid = n.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB);
                        }
                    }
                    "basiq_high" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.basiq_high = n.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB);
                        }
                    }
                    "basiq_level" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.basiq_level = n.clamp(MIN_BASIQ_DB, MAX_BASIQ_DB);
                        }
                    }
                    "lovend_enabled" => cfg.lovend_enabled = as_bool,
                    "lovend_boost" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.lovend_boost = n.min(100);
                        }
                    }
                    "lovend_freq_hz" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.lovend_freq_hz = n.clamp(MIN_LOVEND_HZ, MAX_LOVEND_HZ);
                        }
                    }
                    "lovend_output" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.lovend_output = n.min(MAX_LOVEND_OUT);
                        }
                    }
                    "wider_enabled" => cfg.wider_enabled = as_bool,
                    "wider_amount" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.wider_amount = n.min(MAX_WIDER_PCT);
                        }
                    }
                    "wider_haas_ms" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.wider_haas_ms = n.min(MAX_WIDER_HAAS_MS);
                        }
                    }
                    "panip_enabled" => cfg.panip_enabled = as_bool,
                    "panip_mode" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.panip_mode = n.min(5);
                        }
                    }
                    "panip_flip_l" => cfg.panip_flip_l = as_bool,
                    "panip_flip_r" => cfg.panip_flip_r = as_bool,
                    "panip_pan" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.panip_pan = n.clamp(-100, 100);
                        }
                    }
                    "pitch_enabled" => cfg.pitch_enabled = as_bool,
                    "pitch_semitones" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.pitch_semitones = n.clamp(MIN_PITCH_SEMI, MAX_PITCH_SEMI);
                        }
                    }
                    "pitch_blend" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.pitch_blend = n.min(100);
                        }
                    }
                    "pitch_detune_cents" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.pitch_detune_cents = n.clamp(MIN_PITCH_CENTS, MAX_PITCH_CENTS);
                        }
                    }
                    "cgate_enabled" => cfg.cgate_enabled = as_bool,
                    "cgate_thresh_db" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.cgate_thresh_db =
                                n.clamp(MIN_CLEANGATE_THRESH_DB, MAX_CLEANGATE_THRESH_DB);
                        }
                    }
                    "cgate_range_db" => {
                        if let Ok(n) = val.parse::<i8>() {
                            cfg.cgate_range_db =
                                n.clamp(MIN_CLEANGATE_RANGE_DB, MAX_CLEANGATE_RANGE_DB);
                        }
                    }
                    "cgate_release_ms" => {
                        if let Ok(n) = val.parse::<u16>() {
                            cfg.cgate_release_ms =
                                n.clamp(MIN_CLEANGATE_REL_MS, MAX_CLEANGATE_REL_MS);
                        }
                    }
                    "cgate_comp_pct" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.cgate_comp_pct = n.min(100);
                        }
                    }
                    "cgate_hpf" => cfg.cgate_hpf = as_bool,
                    "crystal_enabled" => cfg.crystal_enabled = as_bool,
                    "crystal_amount" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.crystal_amount = n.min(100);
                        }
                    }
                    "crystal_freq_khz" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.crystal_freq_khz = n.clamp(MIN_CRYSTAL_KHZ, MAX_CRYSTAL_KHZ);
                        }
                    }
                    "crystal_deharsh" => {
                        if let Ok(n) = val.parse::<u8>() {
                            cfg.crystal_deharsh = n.min(100);
                        }
                    }
                    "crystal_hpf" => cfg.crystal_hpf = as_bool,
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
                    "mic_test_stereo" => cfg.mic_test_stereo = as_bool,
                    "voice_msg_stereo" => cfg.voice_msg_stereo = as_bool,
                    "voice_msg_bitrate_kbps" => {
                        if let Ok(n) = val.parse::<u16>() {
                            cfg.voice_msg_bitrate_kbps = n.clamp(64, 510);
                        }
                    }
                    "ui_enabled" => cfg.ui_enabled = as_bool,
                    "ui_minimized" => cfg.ui_minimized = as_bool,
                    "ui_theme" => {
                        if let Some(t) = UiTheme::from_key(val) {
                            cfg.ui_theme = t;
                        }
                    }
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
                    "dismissed_announcement_id" => {
                        cfg.dismissed_announcement_id = val.chars().take(64).collect();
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

/// Parses the Exception Directory (`.pdata` `RUNTIME_FUNCTION` table) location from a PE64 header.
/// Returns `(rva, size, raw_offset)` so callers can slice `.pdata` from either memory or disk.
pub fn parse_pe64_pdata(header: &[u8]) -> Option<(usize, usize, usize)> {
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
    if opt + opt_size > header.len() || opt_size < 144 {
        return None;
    }
    if u16::from_le_bytes(header[opt..opt + 2].try_into().ok()?) != 0x20B {
        return None;
    }
    // OptionalHeader DataDirectory[3] (Exception Table) lives at opt + 112 + 24 = opt + 136
    let exc_rva = u32::from_le_bytes(header[opt + 136..opt + 140].try_into().ok()?) as usize;
    let exc_size = u32::from_le_bytes(header[opt + 140..opt + 144].try_into().ok()?) as usize;
    if exc_rva == 0 || exc_size < 12 {
        return None;
    }
    let sec_table = opt + opt_size;
    if sec_table + num_sections * 40 > header.len() {
        return None;
    }
    for i in 0..num_sections {
        let s = sec_table + i * 40;
        let vsize = u32::from_le_bytes(header[s + 8..s + 12].try_into().ok()?) as usize;
        let srva = u32::from_le_bytes(header[s + 12..s + 16].try_into().ok()?) as usize;
        let rsize = u32::from_le_bytes(header[s + 16..s + 20].try_into().ok()?) as usize;
        let roff = u32::from_le_bytes(header[s + 20..s + 24].try_into().ok()?) as usize;
        let span = vsize.max(rsize);
        if exc_rva >= srva && exc_rva < srva + span {
            let raw_offset = roff + (exc_rva - srva);
            return Some((exc_rva, exc_size, raw_offset));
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
            bitrate_kbps: 256,
            gain_db: 12,
            boost_hotkey_db: 18,
            stereo_width: 145,
            balance: -25,
            swap_lr: true,
            haas_ms: 8,
            eq_bass_db: 4,
            eq_mid_db: -2,
            eq_treble_db: 3,
            hpf_enabled: true,
            gate_db: -42,
            compressor: true,
            hard_clip: true,
            gate_boost_x: 5,
            loudmic_enabled: true,
            loud_maximizer: true,
            loud_max_amount: 80,
            loud_ott: true,
            loud_ott_amount: 70,
            loud_presence: true,
            loud_presence_db: 7,
            loud_saturator: true,
            loud_sat_drive: 55,
            loud_mid_boost: true,
            loud_mid_boost_db: 4,
            loud_raw_apm: true,
            loud_ear_focus: true,
            loud_ear_focus_amt: 85,
            basiq_enabled: true,
            basiq_low: -3,
            basiq_mid: 8,
            basiq_high: 5,
            basiq_level: 6,
            lovend_enabled: true,
            lovend_boost: 70,
            lovend_freq_hz: 85,
            lovend_output: 115,
            wider_enabled: true,
            wider_amount: 140,
            wider_haas_ms: 10,
            panip_enabled: true,
            panip_mode: 2,
            panip_flip_l: true,
            panip_flip_r: false,
            panip_pan: -20,
            pitch_enabled: true,
            pitch_semitones: -4,
            pitch_blend: 65,
            pitch_detune_cents: 15,
            cgate_enabled: true,
            cgate_thresh_db: -38,
            cgate_range_db: -50,
            cgate_release_ms: 160,
            cgate_comp_pct: 40,
            cgate_hpf: true,
            crystal_enabled: true,
            crystal_amount: 65,
            crystal_freq_khz: 8,
            crystal_deharsh: 50,
            crystal_hpf: true,
            cbr: false,
            force_celt: true,
            music_signal: false,
            fullband: true,
            disable_dtx: false,
            complexity: 9,
            lsb_depth: 24,
            apm_stereo_guard: false,
            mic_test_stereo: false,
            voice_msg_stereo: true,
            voice_msg_bitrate_kbps: 256,
            ui_enabled: true,
            ui_minimized: false,
            ui_theme: UiTheme::AnalogRotary,
            ui_offset_x: 42,
            ui_offset_y: 120,
            dismissed_announcement_id: "2026-12-24-01".to_string(),
            verbose_stats: true,
        };
        let parsed = StereoConfig::from_ini(&cfg.to_ini());
        assert_eq!(parsed, cfg);

        let mut prof_cfg = StereoConfig::default();
        AudioProfile::Vocal.apply_to(&mut prof_cfg);
        assert_eq!(AudioProfile::detect(&prof_cfg), Some(AudioProfile::Vocal));
        prof_cfg.swap_lr = true;
        assert_eq!(AudioProfile::detect(&prof_cfg), None);

        // LoudMic profiles only touch LoudMic fields (never overwrite Main/DSP EQ or width)
        prof_cfg.eq_bass_db = 7;
        prof_cfg.stereo_width = 145;
        LoudMicProfile::Punch.apply_to(&mut prof_cfg);
        assert_eq!(LoudMicProfile::detect(&prof_cfg), Some(LoudMicProfile::Punch));
        assert_eq!(prof_cfg.eq_bass_db, 7);
        assert_eq!(prof_cfg.stereo_width, 145);
        assert_eq!(prof_cfg.gate_boost_x, 5);

        // 1-click Ultra Loud snapshot & lossless restore
        let snap = UltraLoudSnapshot::capture(&prof_cfg);
        UltraLoudSnapshot::apply_ultra_loud(&mut prof_cfg);
        assert!(prof_cfg.loudmic_enabled && prof_cfg.loud_ear_focus && prof_cfg.gate_boost_x == 10);
        assert!(prof_cfg.basiq_enabled && prof_cfg.wider_enabled);
        snap.restore(&mut prof_cfg);
        assert_eq!(prof_cfg.gate_boost_x, 5);
        assert!(!prof_cfg.basiq_enabled && !prof_cfg.wider_enabled);
    }

    #[test]
    fn aob_scan_wildcards() {
        let data = [0x10, 0x20, 0x30, 0xAA, 0x40, 0x50, 0x20, 0x30, 0xBB, 0x40];
        let pat = [Some(0x20), Some(0x30), None, Some(0x40)];
        assert_eq!(scan_aob(&data, &pat), vec![1, 6]);
    }

    #[test]
    fn prologue_stolen_len_decoder() {
        // 19B prologue: push rbp..rbx (12B) + sub rsp, 0x208 (7B)
        let p19 = [
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
            0x48, 0x81, 0xEC, 0x08, 0x02, 0x00, 0x00, 0x90,
        ];
        assert_eq!(calc_stolen_len(&p19), Some(19));

        // 15B prologue: mov [rsp+0x10], edx (4) + mov r11, rsp (3) + mov [r11+0x18], r8 (4) + mov [r11+0x20], r9 (4)
        let p15 = [
            0x89, 0x54, 0x24, 0x10, 0x4C, 0x8B, 0xDC, 0x4D, 0x89, 0x43, 0x18, 0x4D, 0x89, 0x4B,
            0x20, 0x53,
        ];
        assert_eq!(calc_stolen_len(&p15), Some(15));

        // RIP-relative mov rax, [rip+0x1234] must be rejected
        let rip_rel = [0x48, 0x8B, 0x05, 0x34, 0x12, 0x00, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90];
        assert_eq!(calc_stolen_len(&rip_rel), None);

        // 14B Phoenix 2.0 opus_encoder_ctl prologue
        let p14 = [
            0x89, 0x54, 0x24, 0x10, 0x4C, 0x89, 0x44, 0x24, 0x18, 0x4C, 0x89, 0x4C, 0x24, 0x20,
            0x53,
        ];
        assert_eq!(calc_stolen_len(&p14), Some(14));

        // 17B Phoenix 2.0 VoiceProcessingStage::configure prologue
        let p17 = [
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xB0,
            0x01, 0x00, 0x00, 0x90,
        ];
        assert_eq!(calc_stolen_len(&p17), Some(17));

        // `ret` (0xC3) before 14B must be rejected so tiny functions are never overrun
        let tiny_ret = [0x90, 0x90, 0xC3, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90];
        assert_eq!(calc_stolen_len(&tiny_ret), None);

        // `66 B8 34 12` = `mov ax, 0x1234` (4 bytes total, not 6) followed by 10x NOP -> 14B exact
        let p66 = [0x66, 0xB8, 0x34, 0x12, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0xC3];
        assert_eq!(calc_stolen_len(&p66), Some(14));
    }

    #[test]
    fn fast_subslice_matches_edge_cases() {
        let hay = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        assert_eq!(find_subslice(&hay, &[0x01, 0x02, 0x03, 0x04]), Some(0));
        assert_eq!(find_subslice(&hay, &[0x05, 0x06, 0x07, 0x08]), Some(4));
        assert_eq!(find_subslice(&hay, &[0x03, 0x04, 0x05, 0x06, 0x07]), Some(2));
        assert_eq!(find_subslice(&hay, &[0x06, 0x07, 0x08]), Some(5));
        assert_eq!(find_subslice(&hay, &[0x09, 0x0A, 0x0B, 0x0C]), None);
    }
}
