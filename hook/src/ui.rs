//! Native Win32/GDI+ docked overlay UI for `phoenix_stereo_hook.dll` (M1 · Studio Accordéon Pro).
//!
//! Features:
//!   - Strict semantic color discipline (1 accent for active DSP, amber = warnings/Mic Test ONLY,
//!     coral/red = clip or active extreme overdrive ONLY, discreet grey footer)
//!   - Hero Row: `True Stereo` + 1-Click `⚡ Ultra Loud` (with lossless snapshot restore)
//!   - Compact Live L/R Meter + WASAPI check + separated `Mic Test` pill + `Φ` phase correlation
//!   - `INSERT FX (x/7)` Built-In VST Rack (`BasiQ`, `LoVend`, `Wider + Haas`, `Panipulator`,
//!     `PitchProof`, `CleanGate`, `Crystal`) with adaptive-height floating VST Wing (auto Left/Right),
//!     real interactive GDI+ rotary potentiometers (vertical drag, wheel, double-click reset),
//!     and 64px live GDI+ geometric visualizers
//!   - `MASTER CHAIN`: 3 clean exclusive accordions (`Volume Booster`, `LOUD Engine & Boost`,
//!     `Opus Codec & Setup`) with borderless summaries, bipolar center-tick sliders, 2×4 dark LED
//!     Opus chips, and smooth 60 FPS ease-out transitions
//!   - 5 live themes via header `◐` cycle + 1-Click Updater + 1-hour Gist announcements

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use phoenix_stereo_shared::{
    updater::{
        self, AnnouncementDisplay, AnnouncementInfo, AnnouncementLevel, UpdateImportance,
        UpdateInfo,
    },
    BuiltInPlugin, PanipulatorMode, StereoConfig, UiTheme, UltraLoudSnapshot, GATE_BOOST_PRESETS,
    MAX_BASIQ_DB, MAX_CLEANGATE_RANGE_DB, MAX_CLEANGATE_REL_MS, MAX_CLEANGATE_THRESH_DB,
    MAX_CRYSTAL_KHZ, MAX_GAIN_DB, MAX_LOVEND_HZ, MAX_LOVEND_OUT, MAX_PITCH_CENTS, MAX_PITCH_SEMI,
    MAX_WIDER_HAAS_MS, MAX_WIDER_PCT, MIN_BASIQ_DB, MIN_CLEANGATE_RANGE_DB, MIN_CLEANGATE_REL_MS,
    MIN_CLEANGATE_THRESH_DB, MIN_CRYSTAL_KHZ, MIN_GAIN_DB, MIN_LOVEND_HZ, MIN_PITCH_CENTS,
    MIN_PITCH_SEMI,
};

use crate::dsp;
use crate::wasapi::{self, WasapiMicInfo};
use crate::win32::*;

// ---------------------------------------------------------------------------
// Public interface & telemetry snapshot
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
pub struct TelemetrySnapshot {
    pub active: bool,
    pub clipping: bool,
    pub gate_closed: bool,
    pub true_stereo: bool,
    pub capture_ch: u32,
    pub bitrate_kbps: u32,
    pub toc: u8,
    pub peak_l: f32,
    pub peak_r: f32,
    pub correlation: f32,
    pub apm_restored: u64,
    pub hooks_active: u32,
    pub hooks_total: u32,
    pub waiting_media: bool,
    pub hook_conflict: bool,
    pub encoder_epoch: u64,
    pub discord_bitrate_kbps: u32,
    pub wasapi: WasapiMicInfo,
}

static UI_RUNNING: AtomicBool = AtomicBool::new(false);
static UI_HWND: AtomicUsize = AtomicUsize::new(0);
static UI_HMODULE: AtomicUsize = AtomicUsize::new(0);

pub fn start_ui_thread(hmod: HMODULE) {
    if UI_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    UI_HMODULE.store(hmod as usize, Ordering::Release);
    unsafe {
        let h = CreateThread(
            core::ptr::null_mut(),
            0,
            ui_thread_proc,
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        );
        if !h.is_null() {
            CloseHandle(h);
        } else {
            UI_RUNNING.store(false, Ordering::Release);
        }
    }
}

pub fn stop_ui_thread() {
    let hwnd = UI_HWND.swap(0, Ordering::AcqRel) as HWND;
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    UI_RUNNING.store(false, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Constants, Geometry & Strict Semantic Palette
// ---------------------------------------------------------------------------

const CLASS_NAME: &str = "PhoenixStereoOverlayWnd";
const TIMER_SYNC: usize = 1;
const TIMER_ANIM: usize = 2;
const HOTKEY_TOGGLE_UI: i32 = 0x5354; // Alt+Shift+S

const PILL_W: i32 = 192;
const PILL_H: i32 = 32;
const PANEL_W: i32 = 318;
const WING_W: i32 = 272;
const WING_GAP: i32 = 8;
const CANVAS_W: i32 = PANEL_W + WING_GAP + WING_W; // 598 fixed while expanded -> zero SetWindowPos jitter!
const CANVAS_H: i32 = 660;
const SPECIAL_SCREEN_H: i32 = 468;
const ANNOUNCEMENT_EXTRA_H: i32 = 34;

const HDR_H: i32 = 38;
const HERO_Y: i32 = 46;
const HERO_H: i32 = 46;
const METER_Y: i32 = 100;
const METER_H: i32 = 54;
const FX_LABEL_Y: i32 = 162;
const FX_ROW1_Y: i32 = 178;
const FX_ROW2_Y: i32 = 216;
const FX_TILE_H: i32 = 33;
const CHAIN_LABEL_Y: i32 = 258;
const ACC_START_Y: i32 = 274;
const ACC_HDR_H: i32 = 30;
const ACC_GAP: i32 = 5;
const FOOTER_H: i32 = 32;

const GAIN_PRESETS: [i16; 5] = [0, 6, 12, 18, 24];
const GAIN_LABELS: [&str; 5] = ["0 dB", "+6", "+12", "+18", "+24"];
const GATE_BOOST_LABELS: [&str; 5] = ["1x", "2x", "5x", "10x", "20x"];
const BITRATE_PRESETS: [u16; 6] = [0, 128, 192, 256, 320, 510];
const BITRATE_LABELS: [&str; 6] = ["Auto", "128k", "192k", "256k", "320k", "510k"];
const WIDER_PRESETS: [u8; 4] = [50, 100, 150, 200];
const PITCH_PRESETS: [i8; 5] = [-12, -5, 0, 5, 12];

const OPUS_FLAG_LABELS: [&str; 8] = [
    "CBR Mode",
    "Force CELT",
    "Music Signal",
    "Fullband 20k",
    "Disable DTX",
    "C10 · 24-bit",
    "APM Guard",
    "VoiceMsg 2ch",
];

const COL_WHITE: COLORREF = rgb(0xF4, 0xF6, 0xFA);

#[inline]
const fn mix_color(a: COLORREF, b: COLORREF, num: u32, den: u32) -> COLORREF {
    let ar = a & 0xFF;
    let ag = (a >> 8) & 0xFF;
    let ab = (a >> 16) & 0xFF;
    let br = b & 0xFF;
    let bg = (b >> 8) & 0xFF;
    let bb = (b >> 16) & 0xFF;
    let inv = den - num;
    let r = ((ar * inv + br * num) / den) as u8;
    let g = ((ag * inv + bg * num) / den) as u8;
    let bl = ((ab * inv + bb * num) / den) as u8;
    rgb(r, g, bl)
}

#[inline]
fn lerp_color(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let n = (t.clamp(0.0, 1.0) * 255.0) as u32;
    mix_color(a, b, n, 255)
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[derive(Clone, Copy)]
struct ThemePalette {
    bg: COLORREF,
    hdr: COLORREF,
    card: COLORREF,
    inset: COLORREF,
    hover: COLORREF,
    border: COLORREF,
    border_focus: COLORREF,
    text: COLORREF,
    bright: COLORREF,
    muted: COLORREF,
    subtle: COLORREF,
    accent: COLORREF,
    accent_hi: COLORREF,
    good: COLORREF,
    warn: COLORREF,
    hot: COLORREF,
    track_off: COLORREF,
    card_r: i32,
    btn_r: i32,
    win_r: i32,
}

fn theme_palette(theme: UiTheme) -> ThemePalette {
    match theme {
        UiTheme::Mana => ThemePalette {
            bg: rgb(0x11, 0x12, 0x15),
            hdr: rgb(0x16, 0x18, 0x1C),
            card: rgb(0x19, 0x1B, 0x20),
            inset: rgb(0x0D, 0x0E, 0x11),
            hover: rgb(0x24, 0x27, 0x30),
            border: rgb(0x28, 0x2C, 0x35),
            border_focus: rgb(0x74, 0x7E, 0x92),
            text: rgb(0xD7, 0xDB, 0xE2),
            bright: rgb(0xF2, 0xF4, 0xF7),
            muted: rgb(0x84, 0x8B, 0x98),
            subtle: rgb(0x5C, 0x62, 0x70),
            accent: rgb(0x58, 0x65, 0xF2),
            accent_hi: rgb(0x82, 0x8D, 0xFF),
            good: rgb(0x23, 0xA5, 0x5A),
            warn: rgb(0xE5, 0xA9, 0x3C),
            hot: rgb(0xEB, 0x45, 0x49),
            track_off: rgb(0x34, 0x38, 0x44),
            card_r: 8,
            btn_r: 5,
            win_r: 12,
        },
        UiTheme::FieldOled => ThemePalette {
            bg: rgb(0x09, 0x0A, 0x0D),
            hdr: rgb(0x10, 0x12, 0x17),
            card: rgb(0x13, 0x15, 0x1B),
            inset: rgb(0x05, 0x06, 0x08),
            hover: rgb(0x1E, 0x22, 0x2C),
            border: rgb(0x24, 0x29, 0x35),
            border_focus: rgb(0x70, 0x79, 0x8E),
            text: rgb(0xDC, 0xE0, 0xE8),
            bright: rgb(0xFA, 0xFB, 0xFC),
            muted: rgb(0x7E, 0x86, 0x96),
            subtle: rgb(0x54, 0x5B, 0x6A),
            accent: rgb(0x38, 0xBD, 0xF8),
            accent_hi: rgb(0x7D, 0xD3, 0xFC),
            good: rgb(0x34, 0xD3, 0x99),
            warn: rgb(0xF0, 0xB2, 0x32),
            hot: rgb(0xF4, 0x3F, 0x5E),
            track_off: rgb(0x2D, 0x32, 0x40),
            card_r: 6,
            btn_r: 4,
            win_r: 10,
        },
        UiTheme::AnalogVu | UiTheme::AnalogRotary => ThemePalette {
            bg: rgb(0x16, 0x19, 0x1F),
            hdr: rgb(0x1D, 0x21, 0x29),
            card: rgb(0x20, 0x25, 0x2E),
            inset: rgb(0x0E, 0x10, 0x14),
            hover: rgb(0x2B, 0x31, 0x3D),
            border: rgb(0x31, 0x38, 0x45),
            border_focus: rgb(0x7D, 0x88, 0x9C),
            text: rgb(0xDD, 0xDA, 0xD2),
            bright: rgb(0xF5, 0xF2, 0xEA),
            muted: rgb(0x8B, 0x92, 0x9F),
            subtle: rgb(0x60, 0x66, 0x74),
            accent: rgb(0x58, 0xA6, 0xFF),
            accent_hi: rgb(0x88, 0xC2, 0xFF),
            good: rgb(0x3F, 0xB9, 0x70),
            warn: rgb(0xE6, 0xAD, 0x42),
            hot: rgb(0xE5, 0x48, 0x4D),
            track_off: rgb(0x3B, 0x42, 0x50),
            card_r: 6,
            btn_r: 4,
            win_r: 10,
        },
        UiTheme::DacOled => ThemePalette {
            bg: rgb(0x0A, 0x0B, 0x0E),
            hdr: rgb(0x11, 0x13, 0x18),
            card: rgb(0x14, 0x17, 0x1E),
            inset: rgb(0x06, 0x07, 0x09),
            hover: rgb(0x20, 0x24, 0x2E),
            border: rgb(0x27, 0x2C, 0x38),
            border_focus: rgb(0x76, 0x80, 0x94),
            text: rgb(0xD8, 0xDC, 0xE4),
            bright: rgb(0xF6, 0xF8, 0xFA),
            muted: rgb(0x82, 0x89, 0x98),
            subtle: rgb(0x58, 0x5F, 0x6E),
            accent: rgb(0x81, 0x8C, 0xF8),
            accent_hi: rgb(0xA5, 0xB4, 0xFC),
            good: rgb(0x34, 0xD3, 0x99),
            warn: rgb(0xF0, 0xB2, 0x32),
            hot: rgb(0xF4, 0x3F, 0x5E),
            track_off: rgb(0x30, 0x35, 0x44),
            card_r: 9,
            btn_r: 6,
            win_r: 12,
        },
    }
}

// ---------------------------------------------------------------------------
// Sections, Knobs, Sliders & Hit Zones
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Accordion {
    Volume = 0,
    Loud = 1,
    Opus = 2,
}

impl Accordion {
    const ALL: [Self; 3] = [Self::Volume, Self::Loud, Self::Opus];

    const fn idx(self) -> usize {
        self as usize
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Volume => "Volume Booster",
            Self::Loud => "LOUD Engine & Boost",
            Self::Opus => "Opus Codec & Setup",
        }
    }

    const fn body_height(self) -> i32 {
        match self {
            Self::Volume => 102,
            Self::Loud => 200,
            Self::Opus => 186,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Gain,
    LoudEarFocus,
    LoudMax,
    LoudOtt,
    LoudSat,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KnobKind {
    BasiqLow,
    BasiqMid,
    BasiqHigh,
    BasiqLevel,
    LovendBoost,
    LovendFreq,
    LovendOut,
    WiderAmount,
    WiderHaas,
    PanipPan,
    PitchSemi,
    PitchBlend,
    PitchDetune,
    CGateThresh,
    CGateRange,
    CGateRelease,
    CGateComp,
    CrystalAmount,
    CrystalFreq,
    CrystalDeharsh,
}

#[derive(Clone, Copy)]
struct KnobSpec {
    kind: KnobKind,
    cx: i32,
    cy: i32,
    dia: i32,
    min: i32,
    max: i32,
    default: i32,
    bipolar: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitZone {
    None,
    PillBody,
    HeaderDrag,
    HeaderThemeCycle,
    HeaderUpdater,
    BtnMinimize,
    BtnHide,
    HeroStereo,
    HeroUltraLoud,
    WasapiCheck,
    MeterMicTest,
    PluginChip(BuiltInPlugin),
    AccHeader(Accordion),
    Slider(SliderKind),
    GainPreset(usize),
    ClipSoft,
    ClipHard,
    LoudToggle,
    LoudBoostPreset(usize),
    LoudStageToggle(usize), // 0=EarFocus, 1=Max, 2=Ott, 3=Sat
    LoudSubChip(usize),     // 0=Presence, 1=MidPunch, 2=RawApm
    BitratePreset(usize),
    OpusFlag(usize), // 0..8
    OpusMicTest,
    SoundSettingsBtn,
    // VST Wing zones
    WingToggle,
    WingClose,
    WingReset,
    Knob(KnobKind),
    WiderPreset(usize),
    PanipMode(usize),
    PanipFlipL,
    PanipFlipR,
    PitchPreset(usize),
    CGateHpfToggle,
    CrystalHpfToggle,
    // Footer & Announcements & Updater
    FooterGithub,
    AnnouncementLink,
    AnnouncementDismiss,
    UpdPrimaryBtn,
    UpdCheckBtn,
    UpdOpenBtn,
    UpdBackBtn,
}

// ---------------------------------------------------------------------------
// Fonts & Double-Buffer Resources
// ---------------------------------------------------------------------------

struct UiFonts {
    title: HFONT,
    bold: HFONT,
    normal: HFONT,
    small: HFONT,
    micro: HFONT,
    mono: HFONT,
    mono_bold: HFONT,
    mono_small: HFONT,
}

impl UiFonts {
    unsafe fn create(dpi: i32) -> Self {
        let sc = |pt: i32| -(pt * dpi + 36) / 72;
        let ui_f = wide_z("Segoe UI");
        let mo_f = wide_z("Consolas");
        let mk = |face: &[u16], h: i32, w: i32| unsafe {
            CreateFontW(
                h,
                0,
                0,
                0,
                w,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                0,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH,
                face.as_ptr(),
            )
        };
        Self {
            title: mk(&ui_f, sc(10), FW_BOLD),
            bold: mk(&ui_f, sc(9), FW_SEMIBOLD),
            normal: mk(&ui_f, sc(9), FW_NORMAL),
            small: mk(&ui_f, sc(8), FW_NORMAL),
            micro: mk(&ui_f, sc(7), FW_SEMIBOLD),
            mono: mk(&mo_f, sc(8), FW_NORMAL),
            mono_bold: mk(&mo_f, sc(8), FW_BOLD),
            mono_small: mk(&mo_f, sc(7), FW_NORMAL),
        }
    }

    unsafe fn destroy(&mut self) {
        for f in [
            self.title,
            self.bold,
            self.normal,
            self.small,
            self.micro,
            self.mono,
            self.mono_bold,
            self.mono_small,
        ] {
            if !f.is_null() {
                unsafe { DeleteObject(f) };
            }
        }
    }
}

struct BackBuffer {
    dc: HDC,
    bmp: HBITMAP,
    pixels: *mut u32,
    mask: Vec<u8>,
    w: i32,
    h: i32,
}

impl BackBuffer {
    const fn empty() -> Self {
        Self {
            dc: core::ptr::null_mut(),
            bmp: core::ptr::null_mut(),
            pixels: core::ptr::null_mut(),
            mask: Vec::new(),
            w: 0,
            h: 0,
        }
    }

    unsafe fn ensure(&mut self, w: i32, h: i32) -> HDC {
        if w <= 0 || h <= 0 {
            return core::ptr::null_mut();
        }
        if !self.dc.is_null() && !self.pixels.is_null() && self.w == w && self.h == h {
            return self.dc;
        }
        unsafe { self.destroy() };
        let screen_dc = unsafe { GetDC(core::ptr::null_mut()) };
        let dc = unsafe { CreateCompatibleDC(screen_dc) };
        if !screen_dc.is_null() {
            unsafe { ReleaseDC(core::ptr::null_mut(), screen_dc) };
        }
        if dc.is_null() {
            return core::ptr::null_mut();
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: core::mem::size_of::<BITMAPINFOHEADER>() as DWORD,
                biWidth: w,
                biHeight: -h, // top-down 32-bit BGRA DIBSection
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [0],
        };
        let mut bits: *mut c_void = core::ptr::null_mut();
        let bmp = unsafe { CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, core::ptr::null_mut(), 0) };
        if !bmp.is_null() && !bits.is_null() {
            unsafe {
                SelectObject(dc, bmp);
                SetBkMode(dc, TRANSPARENT);
            }
            self.dc = dc;
            self.bmp = bmp;
            self.pixels = bits as *mut u32;
            self.mask.resize((w as usize) * (h as usize), 0);
            self.w = w;
            self.h = h;
        } else {
            if !bmp.is_null() {
                unsafe { DeleteObject(bmp) };
            }
            unsafe { DeleteDC(dc) };
            return core::ptr::null_mut();
        }
        self.dc
    }

    unsafe fn clear_transparent(&mut self) {
        if self.pixels.is_null() || self.w <= 0 || self.h <= 0 {
            return;
        }
        let n = (self.w as usize) * (self.h as usize);
        unsafe { core::slice::from_raw_parts_mut(self.pixels, n).fill(0) };
    }

    unsafe fn capture_alpha_mask(&mut self) {
        if self.pixels.is_null() || self.w <= 0 || self.h <= 0 {
            return;
        }
        unsafe { gp_cache_flush() };
        let n = (self.w as usize) * (self.h as usize);
        if self.mask.len() != n {
            self.mask.resize(n, 0);
        }
        let px = unsafe { core::slice::from_raw_parts(self.pixels, n) };
        for (dst, &p) in self.mask.iter_mut().zip(px.iter()) {
            *dst = (p >> 24) as u8;
        }
    }

    unsafe fn apply_alpha_mask(&mut self) {
        if self.pixels.is_null() || self.w <= 0 || self.h <= 0 {
            return;
        }
        unsafe { gp_cache_flush() };
        let n = (self.w as usize) * (self.h as usize);
        let px = unsafe { core::slice::from_raw_parts_mut(self.pixels, n) };
        for (p, &m) in px.iter_mut().zip(self.mask.iter()) {
            if m == 0 {
                *p = 0;
            } else if m == 255 {
                // Fix GDI DrawTextW/FillRect zeroed alpha byte inside opaque panel interior
                *p |= 0xFF00_0000;
            } else {
                // Anti-aliased rounded corner edge pixel: keep GDI+ premultiplied value if present,
                // otherwise premultiply GDI RGB cleanly by `m`.
                let a = (*p >> 24) as u8;
                if a == 0 {
                    let m32 = m as u32;
                    let b = ((*p & 0xFF) * m32 + 127) / 255;
                    let g = (((*p >> 8) & 0xFF) * m32 + 127) / 255;
                    let r = (((*p >> 16) & 0xFF) * m32 + 127) / 255;
                    *p = (m32 << 24) | (r << 16) | (g << 8) | b;
                }
            }
        }
    }

    unsafe fn destroy(&mut self) {
        unsafe { gp_cache_flush() };
        if !self.bmp.is_null() {
            unsafe { DeleteObject(self.bmp) };
            self.bmp = core::ptr::null_mut();
        }
        if !self.dc.is_null() {
            unsafe { DeleteDC(self.dc) };
            self.dc = core::ptr::null_mut();
        }
        self.pixels = core::ptr::null_mut();
        self.mask.clear();
        self.w = 0;
        self.h = 0;
    }
}

// ---------------------------------------------------------------------------
// Overlay State (with 60 FPS Animation Engine)
// ---------------------------------------------------------------------------

struct OverlayState {
    hwnd: HWND,
    owner: HWND,
    dpi: i32,
    cfg: StereoConfig,
    telemetry: TelemetrySnapshot,
    fonts: UiFonts,
    backbuf: BackBuffer,
    hidden_by_user: bool,
    visible: bool,
    hover: HitZone,
    tracking_mouse: bool,
    // Accordion + VST Wing state
    open_acc: Option<Accordion>,
    open_plugin: Option<BuiltInPlugin>,
    last_rendered_plugin: Option<BuiltInPlugin>,
    wing_on_left: bool,
    // 60 FPS smooth animation state (0.0..=1.0)
    acc_anim: [f32; 3],
    wing_anim: f32,
    sw_stereo_t: f32,
    sw_ultra_t: f32,
    sw_loud_t: f32,
    sw_wing_t: f32,
    // Ultra Loud snapshot
    ultra_loud_active: bool,
    pre_ultra_snapshot: Option<UltraLoudSnapshot>,
    // Dragging (window, slider, rotary knob)
    dragging_window: bool,
    drag_start_cursor: POINT,
    drag_start_win: POINT,
    drag_moved: bool,
    dragging_slider: Option<(SliderKind, i32, i32)>,
    dragging_knob: Option<(KnobKind, i32, i32, i32, i32)>, // (kind, start_y, start_val, min, max)
    value_dirty: bool,
    // Live meter smoothing + peak hold
    disp_l: f32,
    disp_r: f32,
    peak_hold_l: f32,
    peak_hold_r: f32,
    hold_ticks_l: u32,
    hold_ticks_r: u32,
    anim_tick: u32,
    // Toast, Updater & Remote Announcements
    toast_text: String,
    toast_until: u64,
    update_screen: bool,
    update_info: Option<UpdateInfo>,
    announcement: Option<AnnouncementInfo>,
    last_ann_gen: u64,
    // Top-anchored Y (relative to Discord client top) so accordions expand strictly DOWNWARD
    top_anchor_y: Option<i32>,
    last_win_rect: (i32, i32, i32, i32),
}

impl OverlayState {
    unsafe fn new(hwnd: HWND) -> Self {
        let dpi = unsafe { get_window_dpi(hwnd) };
        let cfg = crate::get_config();
        let fonts = unsafe { UiFonts::create(dpi) };
        let update_info = crate::available_update();
        let announcement = crate::current_announcement();
        let last_ann_gen = crate::announcement_generation();
        let st_t = if cfg.enabled { 1.0 } else { 0.0 };
        let ld_t = if cfg.loudmic_enabled { 1.0 } else { 0.0 };
        Self {
            hwnd,
            owner: core::ptr::null_mut(),
            dpi,
            cfg,
            telemetry: TelemetrySnapshot::default(),
            fonts,
            backbuf: BackBuffer::empty(),
            hidden_by_user: false,
            visible: false,
            hover: HitZone::None,
            tracking_mouse: false,
            open_acc: Some(Accordion::Volume),
            open_plugin: None,
            last_rendered_plugin: None,
            wing_on_left: false,
            acc_anim: [1.0, 0.0, 0.0],
            wing_anim: 0.0,
            sw_stereo_t: st_t,
            sw_ultra_t: 0.0,
            sw_loud_t: ld_t,
            sw_wing_t: 0.0,
            ultra_loud_active: false,
            pre_ultra_snapshot: None,
            dragging_window: false,
            drag_start_cursor: POINT::default(),
            drag_start_win: POINT::default(),
            drag_moved: false,
            dragging_slider: None,
            dragging_knob: None,
            value_dirty: false,
            disp_l: 0.0,
            disp_r: 0.0,
            peak_hold_l: 0.0,
            peak_hold_r: 0.0,
            hold_ticks_l: 0,
            hold_ticks_r: 0,
            anim_tick: 0,
            toast_text: String::new(),
            toast_until: 0,
            update_screen: false,
            update_info,
            announcement,
            last_ann_gen,
            top_anchor_y: None,
            last_win_rect: (0, 0, 0, 0),
        }
    }

    #[inline]
    fn s(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    #[inline]
    fn to_logical(&self, v: i32) -> i32 {
        (v * 96 + self.dpi / 2) / self.dpi
    }

    #[inline]
    fn pal(&self) -> ThemePalette {
        theme_palette(self.cfg.ui_theme)
    }

    #[inline]
    fn is_minimized(&self) -> bool {
        self.cfg.ui_minimized && !self.update_screen && !self.is_fullscreen_announcement()
    }

    fn visible_announcement(&self) -> Option<&AnnouncementInfo> {
        let ann = self.announcement.as_ref()?;
        if ann.dismissible
            && !self.cfg.dismissed_announcement_id.is_empty()
            && self.cfg.dismissed_announcement_id == ann.id
        {
            return None;
        }
        Some(ann)
    }

    fn is_fullscreen_announcement(&self) -> bool {
        matches!(
            self.visible_announcement(),
            Some(a) if a.display == AnnouncementDisplay::Fullscreen
        )
    }

    fn has_banner_announcement(&self) -> bool {
        matches!(
            self.visible_announcement(),
            Some(a) if a.display == AnnouncementDisplay::Banner
        )
    }

    #[inline]
    fn cur_wing_w(&self) -> i32 {
        if self.is_minimized() || self.update_screen || self.is_fullscreen_announcement() {
            return 0;
        }
        let eased = ease_out_cubic(self.wing_anim);
        ((WING_W as f32) * eased).round() as i32
    }

    #[inline]
    fn is_wing_visible(&self) -> bool {
        self.cur_wing_w() >= 12 && self.last_rendered_plugin.is_some()
    }

    fn plugin_wing_height(plug: BuiltInPlugin) -> i32 {
        // Adaptive compact height per VST plugin with generous vertical clearance under knobs
        match plug {
            BuiltInPlugin::BasiQ => 342,
            BuiltInPlugin::LoVend => 258,
            BuiltInPlugin::Wider => 294,
            BuiltInPlugin::Panipulator => 352,
            BuiltInPlugin::PitchProof => 290,
            BuiltInPlugin::CleanGate => 368,
            BuiltInPlugin::Crystal => 294,
        }
    }

    fn active_wing_height(&self) -> i32 {
        match self.open_plugin.or(self.last_rendered_plugin) {
            Some(p) => Self::plugin_wing_height(p),
            None => 0,
        }
    }

    fn main_panel_height(&self) -> i32 {
        if self.is_minimized() {
            return PILL_H;
        }
        if self.update_screen || self.is_fullscreen_announcement() {
            return SPECIAL_SCREEN_H;
        }
        let mut y = ACC_START_Y;
        for acc in Accordion::ALL {
            y += ACC_HDR_H;
            let t = ease_out_cubic(self.acc_anim[acc.idx()]);
            y += ((acc.body_height() as f32) * t).round() as i32;
            y += ACC_GAP;
        }
        let ann_h = if self.has_banner_announcement() {
            ANNOUNCEMENT_EXTRA_H
        } else {
            0
        };
        y + ann_h + FOOTER_H + 4
    }

    fn current_size(&self) -> (i32, i32) {
        if self.is_minimized() {
            return (PILL_W, PILL_H);
        }
        if self.update_screen || self.is_fullscreen_announcement() {
            return (PANEL_W, SPECIAL_SCREEN_H);
        }
        // Fixed canvas while expanded: transparent exterior is 100% click-through via UpdateLayeredWindow,
        // so accordion & VST wing animations NEVER trigger SetWindowPos / DWM stutter!
        (CANVAS_W, CANVAS_H)
    }

    #[inline]
    fn main_origin_x(&self) -> i32 {
        if self.is_minimized() || self.update_screen || self.is_fullscreen_announcement() {
            0
        } else if self.wing_on_left {
            WING_W + WING_GAP
        } else {
            0
        }
    }

    #[inline]
    fn wing_origin_x(&self) -> i32 {
        if self.wing_on_left {
            0
        } else {
            PANEL_W + WING_GAP
        }
    }

    #[inline]
    fn wing_vis_x(&self) -> i32 {
        let cw = self.cur_wing_w();
        if self.wing_on_left {
            WING_W - cw
        } else {
            PANEL_W + WING_GAP
        }
    }

    fn acc_header_y(&self, target: Accordion) -> i32 {
        let mut y = ACC_START_Y;
        for acc in Accordion::ALL {
            if acc == target {
                return y;
            }
            y += ACC_HDR_H;
            let t = ease_out_cubic(self.acc_anim[acc.idx()]);
            y += ((acc.body_height() as f32) * t).round() as i32;
            y += ACC_GAP;
        }
        y
    }

    fn compute_wing_side(&self, main_x_phys: i32) -> bool {
        let target_hwnd = if !self.owner.is_null() {
            self.owner
        } else {
            self.hwnd
        };
        let hmon = unsafe { MonitorFromWindow(target_hwnd, MONITOR_DEFAULTTONEAREST) };
        if hmon.is_null() {
            return false;
        }
        let mut mi = MONITORINFO {
            cbSize: core::mem::size_of::<MONITORINFO>() as DWORD,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi) } == FALSE {
            return false;
        }
        let needed = self.s(WING_W + WING_GAP + 12);
        let space_right = mi.rcWork.right - (main_x_phys + self.s(PANEL_W));
        let space_left = main_x_phys - mi.rcWork.left;
        space_right < needed && space_left > space_right
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_text = msg.into();
        self.toast_until = unsafe { GetTickCount64() } + 1700;
        unsafe { self.render_layered(None) };
    }

    fn active_toast(&self) -> Option<&str> {
        if !self.toast_text.is_empty() && unsafe { GetTickCount64() } < self.toast_until {
            Some(&self.toast_text)
        } else {
            None
        }
    }

    fn commit_config(&mut self) {
        self.value_dirty = false;
        crate::update_config(self.cfg.clone());
        unsafe { self.render_layered(None) };
    }

    fn apply_live_only(&mut self) {
        self.value_dirty = true;
        crate::apply_dsp_live(&self.cfg);
        unsafe { self.render_layered(None) };
    }

    unsafe fn apply_theme(&mut self, theme: UiTheme) {
        if self.cfg.ui_theme == theme {
            return;
        }
        self.cfg.ui_theme = theme;
        self.commit_config();
        self.show_toast(format!("Theme: {}", theme.label()));
    }

    unsafe fn sync_with_owner(&mut self) {
        if self.owner.is_null() || unsafe { IsWindow(self.owner) } == FALSE {
            self.owner = unsafe { find_main_phoenix_window(self.hwnd) };
            if !self.owner.is_null() {
                unsafe {
                    SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, self.owner as isize);
                }
            }
        }
        if self.owner.is_null() {
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        }
        let owner_vis = unsafe { IsWindowVisible(self.owner) } != FALSE;
        let owner_min = unsafe { IsIconic(self.owner) } != FALSE;
        if !owner_vis || owner_min || self.hidden_by_user {
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        }

        let new_dpi = unsafe { get_window_dpi(self.owner) };
        if new_dpi != self.dpi {
            self.dpi = new_dpi;
            unsafe {
                self.fonts.destroy();
                self.fonts = UiFonts::create(self.dpi);
            }
            self.last_win_rect = (0, 0, 0, 0);
        }

        if self.dragging_window {
            return;
        }

        let mut cr = RECT::default();
        if unsafe { GetClientRect(self.owner, &mut cr) } == FALSE {
            return;
        }
        let mut tl = POINT { x: 0, y: 0 };
        unsafe { ClientToScreen(self.owner, &mut tl) };
        let owner_h_log = self.to_logical(cr.bottom - cr.top);

        let (lw, lh) = self.current_size();
        let w = self.s(lw);
        let h = self.s(lh);
        let main_x = tl.x + self.s(self.cfg.ui_offset_x);
        if !self.is_minimized() {
            self.wing_on_left = self.compute_wing_side(main_x);
        }
        let x = main_x - self.s(self.main_origin_x());
        let y = if self.is_minimized() {
            // Pill stays comfortably docked near bottom-left
            tl.y + (cr.bottom - cr.top) - self.s(self.cfg.ui_offset_y) - h
        } else {
            // Expanded overlay is TOP-ANCHORED so accordions expand strictly DOWNWARD!
            let top_y = *self.top_anchor_y.get_or_insert_with(|| {
                let derived = owner_h_log - self.cfg.ui_offset_y - 520;
                derived.clamp(24, (owner_h_log - 560).max(24))
            });
            tl.y + self.s(top_y)
        };

        let rect_sig = (x, y, w, h);
        if !self.visible || rect_sig != self.last_win_rect {
            self.last_win_rect = rect_sig;
            unsafe {
                self.render_layered(Some(POINT { x, y }));
                if !self.visible {
                    ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
            }
            self.visible = true;
        }
    }

    unsafe fn step_animations_and_telemetry(&mut self) {
        self.anim_tick = self.anim_tick.wrapping_add(1);

        // Poll telemetry & announcements every ~2 frames (32 ms)
        if self.anim_tick % 2 == 0 {
            let snap = crate::read_telemetry();
            let raw_l = snap.peak_l.clamp(0.0, 1.0);
            let raw_r = snap.peak_r.clamp(0.0, 1.0);
            self.disp_l = if raw_l > self.disp_l {
                self.disp_l + (raw_l - self.disp_l) * 0.60
            } else {
                self.disp_l * 0.84
            };
            self.disp_r = if raw_r > self.disp_r {
                self.disp_r + (raw_r - self.disp_r) * 0.60
            } else {
                self.disp_r * 0.84
            };
            if self.disp_l >= self.peak_hold_l {
                self.peak_hold_l = self.disp_l;
                self.hold_ticks_l = 22;
            } else if self.hold_ticks_l > 0 {
                self.hold_ticks_l -= 1;
            } else {
                self.peak_hold_l = (self.peak_hold_l - 0.018).max(self.disp_l);
            }
            if self.disp_r >= self.peak_hold_r {
                self.peak_hold_r = self.disp_r;
                self.hold_ticks_r = 22;
            } else if self.hold_ticks_r > 0 {
                self.hold_ticks_r -= 1;
            } else {
                self.peak_hold_r = (self.peak_hold_r - 0.018).max(self.disp_r);
            }
            self.telemetry = snap;

            let ann_gen = crate::announcement_generation();
            if ann_gen != self.last_ann_gen {
                self.last_ann_gen = ann_gen;
                self.announcement = crate::current_announcement();
                unsafe { self.sync_with_owner() };
            }
            if let Some(info) = crate::available_update() {
                let changed = self
                    .update_info
                    .as_ref()
                    .map(|u| u.latest_version != info.latest_version)
                    .unwrap_or(true);
                if changed {
                    self.update_info = Some(info);
                }
            }
        }

        // Smooth 60 FPS transitions — ZERO SetWindowPos calls, ZERO stutter!
        let mut visual_changed = self.anim_tick % 2 == 0;

        for acc in Accordion::ALL {
            let idx = acc.idx();
            let target = if self.open_acc == Some(acc) { 1.0 } else { 0.0 };
            let diff = target - self.acc_anim[idx];
            if diff.abs() > 0.005 {
                self.acc_anim[idx] += diff * 0.28;
                visual_changed = true;
            } else if self.acc_anim[idx] != target {
                self.acc_anim[idx] = target;
                visual_changed = true;
            }
        }

        let wing_target = if self.open_plugin.is_some() { 1.0 } else { 0.0 };
        let wdiff = wing_target - self.wing_anim;
        if wdiff.abs() > 0.005 {
            self.wing_anim += wdiff * 0.30;
            visual_changed = true;
        } else if self.wing_anim != wing_target {
            self.wing_anim = wing_target;
            if self.open_plugin.is_none() {
                self.last_rendered_plugin = None;
            }
            visual_changed = true;
        }

        let step_sw = |cur: &mut f32, on: bool, changed: &mut bool| {
            let tgt = if on { 1.0 } else { 0.0 };
            let d = tgt - *cur;
            if d.abs() > 0.01 {
                *cur += d * 0.34;
                *changed = true;
            } else if *cur != tgt {
                *cur = tgt;
                *changed = true;
            }
        };
        step_sw(&mut self.sw_stereo_t, self.cfg.enabled, &mut visual_changed);
        step_sw(&mut self.sw_ultra_t, self.ultra_loud_active, &mut visual_changed);
        step_sw(&mut self.sw_loud_t, self.cfg.loudmic_enabled, &mut visual_changed);
        let wing_on = self
            .open_plugin
            .or(self.last_rendered_plugin)
            .map(|p| p.is_enabled(&self.cfg))
            .unwrap_or(false);
        step_sw(&mut self.sw_wing_t, wing_on, &mut visual_changed);

        if visual_changed && self.visible {
            unsafe { self.render_layered(None) };
        }
    }

    // -----------------------------------------------------------------------
    // Status & Summaries
    // -----------------------------------------------------------------------

    fn status_info(&self) -> (COLORREF, String) {
        let p = self.pal();
        if !self.cfg.enabled {
            return (p.muted, "BYPASS".into());
        }
        if self.telemetry.hook_conflict {
            return (p.hot, "CONFLICT".into());
        }
        if self.telemetry.waiting_media || self.telemetry.hooks_active == 0 {
            return (p.warn, "WAIT VC".into());
        }
        if self.ultra_loud_active {
            return (p.hot, format!("ULTRA {}x", self.cfg.gate_boost_x));
        }
        if self.cfg.loudmic_enabled && self.cfg.gate_boost_x > 1 {
            return (p.hot, format!("LIVE {}x", self.cfg.gate_boost_x));
        }
        if self.telemetry.active {
            if self.telemetry.true_stereo {
                return (p.good, "48k STEREO".into());
            }
            return (p.warn, "MONO IN".into());
        }
        (p.good, "READY".into())
    }

    fn acc_summary(&self, acc: Accordion) -> (String, bool, bool) {
        // Returns (text, is_active_accent, is_hot_red)
        match acc {
            Accordion::Volume => {
                let g = self.cfg.gain_db;
                let mode = if self.cfg.hard_clip { "Hard" } else { "Soft" };
                let active = g != 0 || self.cfg.hard_clip;
                let hot = g >= 18 || self.cfg.hard_clip;
                (format!("{:+} dB · {mode}", g), active, hot)
            }
            Accordion::Loud => {
                let on = self.cfg.loudmic_enabled;
                let st = if on { "ON" } else { "OFF" };
                (format!("{st} · {}x", self.cfg.gate_boost_x), on, on)
            }
            Accordion::Opus => {
                let br = if self.cfg.bitrate_kbps == 0 {
                    "Auto".to_string()
                } else {
                    format!("{}k", self.cfg.bitrate_kbps)
                };
                let m = if self.cfg.cbr { "CBR" } else { "VBR" };
                (format!("{br} · {m}"), self.cfg.enabled, false)
            }
        }
    }

    fn plugin_tile_rect(ox: i32, plug: BuiltInPlugin) -> (i32, i32, i32, i32) {
        // Exact integer pixel distribution across `294px` (`ox + 12 .. ox + 306`) so both rows
        // align cleanly with the Hero Row, Live Meter, and Master Chain right edges.
        let gap = 5;
        let idx = plug as usize;
        if idx < 4 {
            const W1: [i32; 4] = [70, 70, 70, 69]; // 279 + 3*5 = 294 exact
            let mut x = ox + 12;
            for w in &W1[..idx] {
                x += *w + gap;
            }
            (x, FX_ROW1_Y, x + W1[idx], FX_ROW1_Y + FX_TILE_H)
        } else {
            const W2: [i32; 3] = [95, 95, 94]; // 284 + 2*5 = 294 exact
            let j = idx - 4;
            let mut x = ox + 12;
            for w in &W2[..j] {
                x += *w + gap;
            }
            (x, FX_ROW2_Y, x + W2[j], FX_ROW2_Y + FX_TILE_H)
        }
    }

    fn knob_specs_for_plugin(&self, plug: BuiltInPlugin) -> Vec<KnobSpec> {
        let wx = self.wing_origin_x();
        let y_top = 146;
        let y_bot = 234;
        match plug {
            BuiltInPlugin::BasiQ => vec![
                KnobSpec { kind: KnobKind::BasiqLow, cx: wx + 74, cy: y_top, dia: 50, min: MIN_BASIQ_DB as i32, max: MAX_BASIQ_DB as i32, default: 0, bipolar: true },
                KnobSpec { kind: KnobKind::BasiqMid, cx: wx + 198, cy: y_top, dia: 50, min: MIN_BASIQ_DB as i32, max: MAX_BASIQ_DB as i32, default: 0, bipolar: true },
                KnobSpec { kind: KnobKind::BasiqHigh, cx: wx + 74, cy: y_bot, dia: 50, min: MIN_BASIQ_DB as i32, max: MAX_BASIQ_DB as i32, default: 0, bipolar: true },
                KnobSpec { kind: KnobKind::BasiqLevel, cx: wx + 198, cy: y_bot, dia: 50, min: MIN_BASIQ_DB as i32, max: MAX_BASIQ_DB as i32, default: 0, bipolar: true },
            ],
            BuiltInPlugin::LoVend => vec![
                KnobSpec { kind: KnobKind::LovendBoost, cx: wx + 50, cy: 156, dia: 50, min: 0, max: 100, default: 55, bipolar: false },
                KnobSpec { kind: KnobKind::LovendFreq, cx: wx + 136, cy: 156, dia: 50, min: MIN_LOVEND_HZ as i32, max: MAX_LOVEND_HZ as i32, default: 75, bipolar: false },
                KnobSpec { kind: KnobKind::LovendOut, cx: wx + 222, cy: 156, dia: 50, min: 50, max: MAX_LOVEND_OUT as i32, default: 100, bipolar: false },
            ],
            BuiltInPlugin::Wider => vec![
                KnobSpec { kind: KnobKind::WiderAmount, cx: wx + 82, cy: 152, dia: 56, min: 0, max: MAX_WIDER_PCT as i32, default: 100, bipolar: false },
                KnobSpec { kind: KnobKind::WiderHaas, cx: wx + 194, cy: 152, dia: 52, min: 0, max: MAX_WIDER_HAAS_MS as i32, default: 0, bipolar: false },
            ],
            BuiltInPlugin::Panipulator => vec![
                KnobSpec { kind: KnobKind::PanipPan, cx: wx + 136, cy: 150, dia: 54, min: -100, max: 100, default: 0, bipolar: true },
            ],
            BuiltInPlugin::PitchProof => vec![
                KnobSpec { kind: KnobKind::PitchSemi, cx: wx + 50, cy: 152, dia: 48, min: MIN_PITCH_SEMI as i32, max: MAX_PITCH_SEMI as i32, default: 0, bipolar: true },
                KnobSpec { kind: KnobKind::PitchBlend, cx: wx + 136, cy: 152, dia: 48, min: 0, max: 100, default: 100, bipolar: false },
                KnobSpec { kind: KnobKind::PitchDetune, cx: wx + 222, cy: 152, dia: 48, min: MIN_PITCH_CENTS as i32, max: MAX_PITCH_CENTS as i32, default: 0, bipolar: true },
            ],
            BuiltInPlugin::CleanGate => vec![
                KnobSpec { kind: KnobKind::CGateThresh, cx: wx + 74, cy: 146, dia: 50, min: MIN_CLEANGATE_THRESH_DB as i32, max: MAX_CLEANGATE_THRESH_DB as i32, default: -42, bipolar: false },
                KnobSpec { kind: KnobKind::CGateRange, cx: wx + 198, cy: 146, dia: 50, min: MIN_CLEANGATE_RANGE_DB as i32, max: MAX_CLEANGATE_RANGE_DB as i32, default: -60, bipolar: false },
                KnobSpec { kind: KnobKind::CGateRelease, cx: wx + 74, cy: 232, dia: 50, min: MIN_CLEANGATE_REL_MS as i32, max: MAX_CLEANGATE_REL_MS as i32, default: 120, bipolar: false },
                KnobSpec { kind: KnobKind::CGateComp, cx: wx + 198, cy: 232, dia: 50, min: 0, max: 100, default: 0, bipolar: false },
            ],
            BuiltInPlugin::Crystal => vec![
                KnobSpec { kind: KnobKind::CrystalAmount, cx: wx + 50, cy: 152, dia: 52, min: 0, max: 100, default: 45, bipolar: false },
                KnobSpec { kind: KnobKind::CrystalFreq, cx: wx + 136, cy: 152, dia: 48, min: MIN_CRYSTAL_KHZ as i32, max: MAX_CRYSTAL_KHZ as i32, default: 7, bipolar: false },
                KnobSpec { kind: KnobKind::CrystalDeharsh, cx: wx + 222, cy: 152, dia: 48, min: 0, max: 100, default: 40, bipolar: false },
            ],
        }
    }

    fn knob_value(&self, k: KnobKind) -> i32 {
        match k {
            KnobKind::BasiqLow => self.cfg.basiq_low as i32,
            KnobKind::BasiqMid => self.cfg.basiq_mid as i32,
            KnobKind::BasiqHigh => self.cfg.basiq_high as i32,
            KnobKind::BasiqLevel => self.cfg.basiq_level as i32,
            KnobKind::LovendBoost => self.cfg.lovend_boost as i32,
            KnobKind::LovendFreq => self.cfg.lovend_freq_hz as i32,
            KnobKind::LovendOut => self.cfg.lovend_output as i32,
            KnobKind::WiderAmount => self.cfg.wider_amount as i32,
            KnobKind::WiderHaas => self.cfg.wider_haas_ms as i32,
            KnobKind::PanipPan => self.cfg.panip_pan as i32,
            KnobKind::PitchSemi => self.cfg.pitch_semitones as i32,
            KnobKind::PitchBlend => self.cfg.pitch_blend as i32,
            KnobKind::PitchDetune => self.cfg.pitch_detune_cents as i32,
            KnobKind::CGateThresh => self.cfg.cgate_thresh_db as i32,
            KnobKind::CGateRange => self.cfg.cgate_range_db as i32,
            KnobKind::CGateRelease => self.cfg.cgate_release_ms as i32,
            KnobKind::CGateComp => self.cfg.cgate_comp_pct as i32,
            KnobKind::CrystalAmount => self.cfg.crystal_amount as i32,
            KnobKind::CrystalFreq => self.cfg.crystal_freq_khz as i32,
            KnobKind::CrystalDeharsh => self.cfg.crystal_deharsh as i32,
        }
    }

    fn knob_label_and_text(&self, k: KnobKind) -> (&'static str, String) {
        let v = self.knob_value(k);
        match k {
            KnobKind::BasiqLow => ("LOW", format!("{:+} dB", v)),
            KnobKind::BasiqMid => ("MID", format!("{:+} dB", v)),
            KnobKind::BasiqHigh => ("HIGH", format!("{:+} dB", v)),
            KnobKind::BasiqLevel => ("LEVEL", format!("{:+} dB", v)),
            KnobKind::LovendBoost => ("BOOST", format!("{v}%")),
            KnobKind::LovendFreq => ("FREQ", format!("{v} Hz")),
            KnobKind::LovendOut => ("OUTPUT", format!("{v}%")),
            KnobKind::WiderAmount => ("WIDTH", format!("{v}%")),
            KnobKind::WiderHaas => ("HAAS", if v == 0 { "Off".into() } else { format!("{v} ms") }),
            KnobKind::PanipPan => (
                "PAN",
                if v == 0 {
                    "Ctr".into()
                } else if v < 0 {
                    format!("L{}", -v)
                } else {
                    format!("R{v}")
                },
            ),
            KnobKind::PitchSemi => ("SEMI", format!("{:+} st", v)),
            KnobKind::PitchBlend => ("BLEND", format!("{v}%")),
            KnobKind::PitchDetune => ("DETUNE", format!("{:+} c", v)),
            KnobKind::CGateThresh => ("THRESH", format!("{v} dB")),
            KnobKind::CGateRange => ("FLOOR", if v <= -80 { "Mute".into() } else { format!("{v} dB") }),
            KnobKind::CGateRelease => ("RELEASE", format!("{v} ms")),
            KnobKind::CGateComp => ("COMP", format!("{v}%")),
            KnobKind::CrystalAmount => ("CRYSTAL", format!("{v}%")),
            KnobKind::CrystalFreq => ("AIR FREQ", format!("{v} kHz")),
            KnobKind::CrystalDeharsh => ("DE-HARSH", format!("{v}%")),
        }
    }

    fn set_knob_value(&mut self, k: KnobKind, val: i32) {
        match k {
            KnobKind::BasiqLow => { self.cfg.basiq_low = val.clamp(MIN_BASIQ_DB as i32, MAX_BASIQ_DB as i32) as i8; self.cfg.basiq_enabled = true; }
            KnobKind::BasiqMid => { self.cfg.basiq_mid = val.clamp(MIN_BASIQ_DB as i32, MAX_BASIQ_DB as i32) as i8; self.cfg.basiq_enabled = true; }
            KnobKind::BasiqHigh => { self.cfg.basiq_high = val.clamp(MIN_BASIQ_DB as i32, MAX_BASIQ_DB as i32) as i8; self.cfg.basiq_enabled = true; }
            KnobKind::BasiqLevel => { self.cfg.basiq_level = val.clamp(MIN_BASIQ_DB as i32, MAX_BASIQ_DB as i32) as i8; self.cfg.basiq_enabled = true; }
            KnobKind::LovendBoost => { self.cfg.lovend_boost = val.clamp(0, 100) as u8; self.cfg.lovend_enabled = true; }
            KnobKind::LovendFreq => { self.cfg.lovend_freq_hz = val.clamp(MIN_LOVEND_HZ as i32, MAX_LOVEND_HZ as i32) as u8; self.cfg.lovend_enabled = true; }
            KnobKind::LovendOut => { self.cfg.lovend_output = val.clamp(50, MAX_LOVEND_OUT as i32) as u8; self.cfg.lovend_enabled = true; }
            KnobKind::WiderAmount => { self.cfg.wider_amount = val.clamp(0, MAX_WIDER_PCT as i32) as u8; self.cfg.wider_enabled = true; }
            KnobKind::WiderHaas => { self.cfg.wider_haas_ms = val.clamp(0, MAX_WIDER_HAAS_MS as i32) as u8; self.cfg.wider_enabled = true; }
            KnobKind::PanipPan => { self.cfg.panip_pan = val.clamp(-100, 100) as i8; self.cfg.panip_enabled = true; }
            KnobKind::PitchSemi => { self.cfg.pitch_semitones = val.clamp(MIN_PITCH_SEMI as i32, MAX_PITCH_SEMI as i32) as i8; self.cfg.pitch_enabled = true; }
            KnobKind::PitchBlend => { self.cfg.pitch_blend = val.clamp(0, 100) as u8; self.cfg.pitch_enabled = true; }
            KnobKind::PitchDetune => { self.cfg.pitch_detune_cents = val.clamp(MIN_PITCH_CENTS as i32, MAX_PITCH_CENTS as i32) as i8; self.cfg.pitch_enabled = true; }
            KnobKind::CGateThresh => { self.cfg.cgate_thresh_db = val.clamp(MIN_CLEANGATE_THRESH_DB as i32, MAX_CLEANGATE_THRESH_DB as i32) as i8; self.cfg.cgate_enabled = true; }
            KnobKind::CGateRange => { self.cfg.cgate_range_db = val.clamp(MIN_CLEANGATE_RANGE_DB as i32, MAX_CLEANGATE_RANGE_DB as i32) as i8; self.cfg.cgate_enabled = true; }
            KnobKind::CGateRelease => { self.cfg.cgate_release_ms = val.clamp(MIN_CLEANGATE_REL_MS as i32, MAX_CLEANGATE_REL_MS as i32) as u16; self.cfg.cgate_enabled = true; }
            KnobKind::CGateComp => { self.cfg.cgate_comp_pct = val.clamp(0, 100) as u8; self.cfg.cgate_enabled = true; }
            KnobKind::CrystalAmount => { self.cfg.crystal_amount = val.clamp(0, 100) as u8; self.cfg.crystal_enabled = true; }
            KnobKind::CrystalFreq => { self.cfg.crystal_freq_khz = val.clamp(MIN_CRYSTAL_KHZ as i32, MAX_CRYSTAL_KHZ as i32) as u8; self.cfg.crystal_enabled = true; }
            KnobKind::CrystalDeharsh => { self.cfg.crystal_deharsh = val.clamp(0, 100) as u8; self.cfg.crystal_enabled = true; }
        }
    }

    // -----------------------------------------------------------------------
    // Hit-Testing
    // -----------------------------------------------------------------------

    fn hit_test(&self, lx: i32, ly: i32) -> HitZone {
        if self.is_minimized() {
            return if in_rect(lx, ly, 0, 0, PILL_W, PILL_H) {
                HitZone::PillBody
            } else {
                HitZone::None
            };
        }

        let ox = self.main_origin_x();
        let mh = self.main_panel_height();

        if self.is_fullscreen_announcement() {
            return self.hit_test_fullscreen_ann(lx, ly);
        }
        if self.update_screen {
            return self.hit_test_updater(lx, ly);
        }

        // Main Header (0..38)
        if in_rect(lx, ly, ox, 0, ox + PANEL_W, HDR_H) {
            if in_rect(lx, ly, ox + PANEL_W - 28, 7, ox + PANEL_W - 6, 31) {
                return HitZone::BtnHide;
            }
            if in_rect(lx, ly, ox + PANEL_W - 52, 7, ox + PANEL_W - 30, 31) {
                return HitZone::BtnMinimize;
            }
            if in_rect(lx, ly, ox + PANEL_W - 76, 7, ox + PANEL_W - 54, 31) {
                return HitZone::HeaderUpdater;
            }
            if in_rect(lx, ly, ox + PANEL_W - 100, 7, ox + PANEL_W - 78, 31) {
                return HitZone::HeaderThemeCycle;
            }
            return HitZone::HeaderDrag;
        }

        // Hero Row
        if in_rect(lx, ly, ox + 12, HERO_Y, ox + 156, HERO_Y + HERO_H) {
            return HitZone::HeroStereo;
        }
        if in_rect(lx, ly, ox + 162, HERO_Y, ox + PANEL_W - 12, HERO_Y + HERO_H) {
            return HitZone::HeroUltraLoud;
        }

        // Live Meter card: WASAPI left, separated Mic Test pill right
        if in_rect(lx, ly, ox + 18, METER_Y + 34, ox + 178, METER_Y + METER_H - 2) {
            return HitZone::WasapiCheck;
        }
        if in_rect(lx, ly, ox + 182, METER_Y + 34, ox + 252, METER_Y + METER_H - 2) {
            return HitZone::MeterMicTest;
        }

        // INSERT FX (7 VST tiles — left-click anywhere opens/closes VST Wing without enabling!)
        for plug in BuiltInPlugin::ALL {
            let (l, t, r, b) = Self::plugin_tile_rect(ox, plug);
            if in_rect(lx, ly, l, t, r, b) {
                return HitZone::PluginChip(plug);
            }
        }

        // MASTER CHAIN (3 Exclusive Accordions)
        for acc in Accordion::ALL {
            let hy = self.acc_header_y(acc);
            if in_rect(lx, ly, ox + 12, hy, ox + PANEL_W - 12, hy + ACC_HDR_H) {
                return HitZone::AccHeader(acc);
            }
            if self.open_acc == Some(acc) && self.acc_anim[acc.idx()] > 0.75 {
                let by = hy + ACC_HDR_H;
                if in_rect(lx, ly, ox + 12, by, ox + PANEL_W - 12, by + acc.body_height()) {
                    return self.hit_test_acc_body(acc, ox, by, lx, ly);
                }
            }
        }

        // Banner Announcement
        if self.has_banner_announcement() {
            let ay = mh - FOOTER_H - ANNOUNCEMENT_EXTRA_H - 2;
            if in_rect(lx, ly, ox + 12, ay, ox + PANEL_W - 12, ay + 28) {
                if let Some(a) = self.visible_announcement() {
                    if a.dismissible && in_rect(lx, ly, ox + PANEL_W - 34, ay + 2, ox + PANEL_W - 14, ay + 26) {
                        return HitZone::AnnouncementDismiss;
                    }
                }
                return HitZone::AnnouncementLink;
            }
        }

        // Footer GitHub
        if in_rect(lx, ly, ox + 12, mh - FOOTER_H, ox + 180, mh - 4) {
            return HitZone::FooterGithub;
        }

        // VST Side Wing
        if self.wing_anim > 0.75 {
            if let Some(plug) = self.open_plugin {
                return self.hit_test_wing(plug, lx, ly);
            }
        }

        HitZone::None
    }

    fn hit_test_acc_body(&self, acc: Accordion, ox: i32, by: i32, lx: i32, ly: i32) -> HitZone {
        match acc {
            Accordion::Volume => {
                if in_rect(lx, ly, ox + 66, by + 8, ox + 252, by + 30) {
                    return HitZone::Slider(SliderKind::Gain);
                }
                const GW: [i32; 5] = [52, 52, 53, 52, 53]; // 262 + 4*4 = 278 exact
                let mut x = ox + 20;
                for (i, &w) in GW.iter().enumerate() {
                    if in_rect(lx, ly, x, by + 38, x + w, by + 62) {
                        return HitZone::GainPreset(i);
                    }
                    x += w + 4;
                }
                if in_rect(lx, ly, ox + 20, by + 68, ox + 156, by + 94) {
                    return HitZone::ClipSoft;
                }
                if in_rect(lx, ly, ox + 162, by + 68, ox + PANEL_W - 20, by + 94) {
                    return HitZone::ClipHard;
                }
            }
            Accordion::Loud => {
                if in_rect(lx, ly, ox + 20, by + 6, ox + PANEL_W - 20, by + 28) {
                    return HitZone::LoudToggle;
                }
                const BW: [i32; 5] = [52, 52, 53, 52, 53]; // 278 exact
                let mut x = ox + 20;
                for (i, &w) in BW.iter().enumerate() {
                    if in_rect(lx, ly, x, by + 34, x + w, by + 56) {
                        return HitZone::LoudBoostPreset(i);
                    }
                    x += w + 4;
                }
                let sliders = [
                    SliderKind::LoudEarFocus,
                    SliderKind::LoudMax,
                    SliderKind::LoudOtt,
                    SliderKind::LoudSat,
                ];
                for (i, sk) in sliders.iter().enumerate() {
                    let sy = by + 64 + i as i32 * 26;
                    if in_rect(lx, ly, ox + 18, sy, ox + 92, sy + 22) {
                        return HitZone::LoudStageToggle(i);
                    }
                    if in_rect(lx, ly, ox + 94, sy, ox + 256, sy + 22) {
                        return HitZone::Slider(*sk);
                    }
                }
                const CW: [i32; 3] = [90, 90, 90]; // 270 + 2*4 = 278 exact
                let mut cx = ox + 20;
                for (i, &w) in CW.iter().enumerate() {
                    if in_rect(lx, ly, cx, by + 170, cx + w, by + 193) {
                        return HitZone::LoudSubChip(i);
                    }
                    cx += w + 4;
                }
            }
            Accordion::Opus => {
                let bw = 43;
                for i in 0..6 {
                    let x = ox + 20 + i as i32 * (bw + 4);
                    if in_rect(lx, ly, x, by + 8, x + bw, by + 30) {
                        return HitZone::BitratePreset(i);
                    }
                }
                // 2x4 dark LED chips
                let cw = 136;
                for i in 0..8 {
                    let col = (i % 2) as i32;
                    let row = (i / 2) as i32;
                    let x = ox + 20 + col * (cw + 6);
                    let y = by + 38 + row * 28;
                    if in_rect(lx, ly, x, y, x + cw, y + 23) {
                        return HitZone::OpusFlag(i);
                    }
                }
                // Utility row: Mic Test 2ch (amber) + Sound Settings
                if in_rect(lx, ly, ox + 20, by + 154, ox + 156, by + 178) {
                    return HitZone::OpusMicTest;
                }
                if in_rect(lx, ly, ox + 162, by + 154, ox + PANEL_W - 20, by + 178) {
                    return HitZone::SoundSettingsBtn;
                }
            }
        }
        HitZone::None
    }

    fn hit_test_wing(&self, plug: BuiltInPlugin, lx: i32, ly: i32) -> HitZone {
        let wx = self.wing_origin_x();
        let wh = Self::plugin_wing_height(plug);
        if !in_rect(lx, ly, wx, 0, wx + WING_W, wh) {
            return HitZone::None;
        }
        if in_rect(lx, ly, wx + WING_W - 28, 7, wx + WING_W - 6, 31) {
            return HitZone::WingClose;
        }
        if in_rect(lx, ly, wx + WING_W - 64, 9, wx + WING_W - 32, 29) {
            return HitZone::WingToggle;
        }
        if in_rect(lx, ly, wx + WING_W - 72, wh - 28, wx + WING_W - 10, wh - 6) {
            return HitZone::WingReset;
        }
        // Rotary knobs
        for ks in self.knob_specs_for_plugin(plug) {
            let r = ks.dia / 2 + 12;
            if in_rect(lx, ly, ks.cx - r, ks.cy - r, ks.cx + r, ks.cy + r + 18) {
                return HitZone::Knob(ks.kind);
            }
        }
        match plug {
            BuiltInPlugin::Wider => {
                let bw = 59;
                for i in 0..4 {
                    let x = wx + 12 + i as i32 * (bw + 4);
                    if in_rect(lx, ly, x, 222, x + bw, 246) {
                        return HitZone::WiderPreset(i);
                    }
                }
            }
            BuiltInPlugin::Panipulator => {
                const MW: [i32; 3] = [79, 80, 79]; // 238 + 2*5 = 248 exact
                for i in 0..6 {
                    let col = i % 3;
                    let row = (i / 3) as i32;
                    let mut x = wx + 12;
                    for &w in &MW[..col] {
                        x += w + 5;
                    }
                    let y = 216 + row * 28;
                    if in_rect(lx, ly, x, y, x + MW[col], y + 23) {
                        return HitZone::PanipMode(i);
                    }
                }
                if in_rect(lx, ly, wx + 12, 278, wx + 133, 303) {
                    return HitZone::PanipFlipL;
                }
                if in_rect(lx, ly, wx + 139, 278, wx + WING_W - 12, 303) {
                    return HitZone::PanipFlipR;
                }
            }
            BuiltInPlugin::PitchProof => {
                const PW: [i32; 5] = [46, 46, 48, 46, 46]; // 232 + 4*4 = 248 exact
                let mut x = wx + 12;
                for (i, &w) in PW.iter().enumerate() {
                    if in_rect(lx, ly, x, 220, x + w, 244) {
                        return HitZone::PitchPreset(i);
                    }
                    x += w + 4;
                }
            }
            BuiltInPlugin::CleanGate => {
                if in_rect(lx, ly, wx + 12, 298, wx + WING_W - 12, 322) {
                    return HitZone::CGateHpfToggle;
                }
            }
            BuiltInPlugin::Crystal => {
                if in_rect(lx, ly, wx + 12, 222, wx + WING_W - 12, 246) {
                    return HitZone::CrystalHpfToggle;
                }
            }
            _ => {}
        }
        HitZone::None
    }

    fn hit_test_fullscreen_ann(&self, lx: i32, ly: i32) -> HitZone {
        if in_rect(lx, ly, 0, 0, PANEL_W, HDR_H) {
            if in_rect(lx, ly, PANEL_W - 28, 7, PANEL_W - 6, 31) {
                return HitZone::BtnHide;
            }
            return HitZone::HeaderDrag;
        }
        if let Some(a) = self.visible_announcement() {
            if a.url.as_deref().is_some_and(|u| !u.is_empty())
                && in_rect(lx, ly, 24, 344, PANEL_W - 24, 382)
            {
                return HitZone::AnnouncementLink;
            }
            if a.dismissible && in_rect(lx, ly, 24, 392, PANEL_W - 24, 426) {
                return HitZone::AnnouncementDismiss;
            }
        }
        HitZone::None
    }

    fn hit_test_updater(&self, lx: i32, ly: i32) -> HitZone {
        if in_rect(lx, ly, 0, 0, PANEL_W, HDR_H) {
            if in_rect(lx, ly, PANEL_W - 28, 7, PANEL_W - 6, 31) {
                return HitZone::BtnHide;
            }
            if in_rect(lx, ly, PANEL_W - 54, 7, PANEL_W - 30, 31) {
                return HitZone::UpdBackBtn;
            }
            return HitZone::HeaderDrag;
        }
        if in_rect(lx, ly, 16, 260, PANEL_W - 16, 294) {
            return HitZone::UpdPrimaryBtn;
        }
        if in_rect(lx, ly, 16, 304, 154, 332) {
            return HitZone::UpdCheckBtn;
        }
        if in_rect(lx, ly, 162, 304, PANEL_W - 16, 332) {
            return HitZone::UpdOpenBtn;
        }
        if in_rect(lx, ly, 16, 342, PANEL_W - 16, 370) {
            return HitZone::UpdBackBtn;
        }
        HitZone::None
    }

    // -----------------------------------------------------------------------
    // Click, Slider & Knob Handlers
    // -----------------------------------------------------------------------

    fn slider_track_x(&self, kind: SliderKind) -> (i32, i32) {
        let ox = self.main_origin_x();
        match kind {
            SliderKind::Gain => (ox + 68, ox + 250),
            _ => (ox + 96, ox + 254),
        }
    }

    fn apply_slider_at(&mut self, kind: SliderKind, lx: i32, x0: i32, x1: i32) {
        let t = ((lx - x0) as f32 / (x1 - x0).max(1) as f32).clamp(0.0, 1.0);
        match kind {
            SliderKind::Gain => {
                let v = MIN_GAIN_DB as f32 + t * (MAX_GAIN_DB - MIN_GAIN_DB) as f32;
                self.cfg.gain_db = (v.round() as i16).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                self.ultra_loud_active = false;
            }
            SliderKind::LoudEarFocus => {
                self.cfg.loud_ear_focus_amt = (t * 100.0).round() as u8;
                self.cfg.loud_ear_focus = true;
                self.cfg.loudmic_enabled = true;
            }
            SliderKind::LoudMax => {
                self.cfg.loud_max_amount = (t * 100.0).round() as u8;
                self.cfg.loud_maximizer = true;
                self.cfg.loudmic_enabled = true;
            }
            SliderKind::LoudOtt => {
                self.cfg.loud_ott_amount = (t * 100.0).round() as u8;
                self.cfg.loud_ott = true;
                self.cfg.loudmic_enabled = true;
            }
            SliderKind::LoudSat => {
                self.cfg.loud_sat_drive = (t * 100.0).round() as u8;
                self.cfg.loud_saturator = true;
                self.cfg.loudmic_enabled = true;
            }
        }
        self.apply_live_only();
    }

    unsafe fn handle_click(&mut self, zone: HitZone) {
        match zone {
            HitZone::None | HitZone::HeaderDrag | HitZone::Slider(_) | HitZone::Knob(_) => {}
            HitZone::PillBody => {
                self.cfg.ui_minimized = false;
                self.commit_config();
                unsafe { self.sync_with_owner() };
            }
            HitZone::HeaderThemeCycle => {
                let next = self.cfg.ui_theme.next();
                unsafe { self.apply_theme(next) };
            }
            HitZone::HeaderUpdater => {
                self.update_screen = !self.update_screen;
                if self.update_screen {
                    self.open_plugin = None;
                    crate::trigger_update_check_async();
                }
                unsafe { self.sync_with_owner() };
                unsafe { self.render_layered(None) };
            }
            HitZone::BtnMinimize => {
                self.update_screen = false;
                self.open_plugin = None;
                self.wing_anim = 0.0;
                self.last_rendered_plugin = None;
                self.cfg.ui_minimized = true;
                self.commit_config();
                unsafe { self.sync_with_owner() };
            }
            HitZone::BtnHide => {
                self.hidden_by_user = true;
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            HitZone::HeroStereo => {
                self.cfg.enabled = !self.cfg.enabled;
                self.commit_config();
                self.show_toast(if self.cfg.enabled {
                    "True Stereo: ON"
                } else {
                    "True Stereo: BYPASS"
                });
            }
            HitZone::HeroUltraLoud => {
                if !self.ultra_loud_active {
                    self.pre_ultra_snapshot = Some(UltraLoudSnapshot::capture(&self.cfg));
                    UltraLoudSnapshot::apply_ultra_loud(&mut self.cfg);
                    self.cfg.enabled = true;
                    self.ultra_loud_active = true;
                    self.commit_config();
                    self.show_toast("ULTRA LOUD: ON (10x · Ear Focus)");
                } else {
                    if let Some(snap) = self.pre_ultra_snapshot.take() {
                        snap.restore(&mut self.cfg);
                    }
                    self.ultra_loud_active = false;
                    self.commit_config();
                    self.show_toast("ULTRA LOUD: Restored");
                }
            }
            HitZone::WasapiCheck => {
                if self.telemetry.wasapi.needs_warning() {
                    open_sound_recording_settings();
                    self.show_toast("Opened Sound Settings");
                } else {
                    wasapi::trigger_probe_async();
                    let info = wasapi::snapshot();
                    self.telemetry.wasapi = info;
                    self.show_toast(info.summary());
                }
            }
            HitZone::MeterMicTest | HitZone::OpusMicTest => {
                self.cfg.mic_test_stereo = !self.cfg.mic_test_stereo;
                self.commit_config();
                self.show_toast(if self.cfg.mic_test_stereo {
                    "Mic Test 2ch: ON"
                } else {
                    "Mic Test 2ch: OFF"
                });
            }
            HitZone::PluginChip(plug) => {
                if self.open_plugin == Some(plug) {
                    self.open_plugin = None;
                } else {
                    self.open_plugin = Some(plug);
                    self.last_rendered_plugin = Some(plug);
                }
                unsafe { self.render_layered(None) };
            }
            HitZone::AccHeader(acc) => {
                self.open_acc = if self.open_acc == Some(acc) {
                    None
                } else {
                    Some(acc)
                };
                unsafe { self.render_layered(None) };
            }
            HitZone::GainPreset(i) => {
                self.cfg.gain_db = GAIN_PRESETS[i];
                self.ultra_loud_active = false;
                self.commit_config();
            }
            HitZone::ClipSoft => {
                self.cfg.hard_clip = false;
                self.commit_config();
            }
            HitZone::ClipHard => {
                self.cfg.hard_clip = true;
                self.commit_config();
            }
            HitZone::LoudToggle => {
                self.cfg.loudmic_enabled = !self.cfg.loudmic_enabled;
                if !self.cfg.loudmic_enabled {
                    self.ultra_loud_active = false;
                }
                self.commit_config();
            }
            HitZone::LoudBoostPreset(i) => {
                self.cfg.gate_boost_x = GATE_BOOST_PRESETS[i];
                if self.cfg.gate_boost_x > 1 {
                    self.cfg.loudmic_enabled = true;
                }
                self.commit_config();
            }
            HitZone::LoudStageToggle(i) => {
                match i {
                    0 => self.cfg.loud_ear_focus = !self.cfg.loud_ear_focus,
                    1 => self.cfg.loud_maximizer = !self.cfg.loud_maximizer,
                    2 => self.cfg.loud_ott = !self.cfg.loud_ott,
                    3 => self.cfg.loud_saturator = !self.cfg.loud_saturator,
                    _ => {}
                }
                self.commit_config();
            }
            HitZone::LoudSubChip(i) => {
                match i {
                    0 => self.cfg.loud_presence = !self.cfg.loud_presence,
                    1 => self.cfg.loud_mid_boost = !self.cfg.loud_mid_boost,
                    2 => self.cfg.loud_raw_apm = !self.cfg.loud_raw_apm,
                    _ => {}
                }
                self.commit_config();
            }
            HitZone::BitratePreset(i) => {
                self.cfg.bitrate_kbps = BITRATE_PRESETS[i];
                self.commit_config();
            }
            HitZone::OpusFlag(i) => {
                match i {
                    0 => self.cfg.cbr = !self.cfg.cbr,
                    1 => self.cfg.force_celt = !self.cfg.force_celt,
                    2 => self.cfg.music_signal = !self.cfg.music_signal,
                    3 => self.cfg.fullband = !self.cfg.fullband,
                    4 => self.cfg.disable_dtx = !self.cfg.disable_dtx,
                    5 => {
                        if self.cfg.complexity >= 10 && self.cfg.lsb_depth >= 24 {
                            self.cfg.complexity = 8;
                        } else {
                            self.cfg.complexity = 10;
                            self.cfg.lsb_depth = 24;
                        }
                    }
                    6 => self.cfg.apm_stereo_guard = !self.cfg.apm_stereo_guard,
                    7 => self.cfg.voice_msg_stereo = !self.cfg.voice_msg_stereo,
                    _ => {}
                }
                self.commit_config();
            }
            HitZone::SoundSettingsBtn => {
                open_sound_recording_settings();
                self.show_toast("Opened Windows Sound Settings");
            }
            HitZone::WingToggle => {
                if let Some(p) = self.open_plugin {
                    let next = !p.is_enabled(&self.cfg);
                    p.set_enabled(&mut self.cfg, next);
                    self.commit_config();
                }
            }
            HitZone::WingClose => {
                self.open_plugin = None;
                unsafe { self.render_layered(None) };
            }
            HitZone::WingReset => {
                if let Some(p) = self.open_plugin {
                    match p {
                        BuiltInPlugin::BasiQ => {
                            self.cfg.basiq_low = 0;
                            self.cfg.basiq_mid = 0;
                            self.cfg.basiq_high = 0;
                            self.cfg.basiq_level = 0;
                        }
                        BuiltInPlugin::LoVend => {
                            self.cfg.lovend_boost = 55;
                            self.cfg.lovend_freq_hz = 75;
                            self.cfg.lovend_output = 100;
                        }
                        BuiltInPlugin::Wider => {
                            self.cfg.wider_amount = 100;
                            self.cfg.wider_haas_ms = 0;
                        }
                        BuiltInPlugin::Panipulator => {
                            self.cfg.panip_mode = 0;
                            self.cfg.panip_flip_l = false;
                            self.cfg.panip_flip_r = false;
                            self.cfg.panip_pan = 0;
                        }
                        BuiltInPlugin::PitchProof => {
                            self.cfg.pitch_semitones = 0;
                            self.cfg.pitch_blend = 100;
                            self.cfg.pitch_detune_cents = 0;
                        }
                        BuiltInPlugin::CleanGate => {
                            self.cfg.cgate_thresh_db = -42;
                            self.cfg.cgate_range_db = -60;
                            self.cfg.cgate_release_ms = 120;
                            self.cfg.cgate_comp_pct = 0;
                            self.cfg.cgate_hpf = true;
                        }
                        BuiltInPlugin::Crystal => {
                            self.cfg.crystal_amount = 45;
                            self.cfg.crystal_freq_khz = 7;
                            self.cfg.crystal_deharsh = 40;
                            self.cfg.crystal_hpf = false;
                        }
                    }
                    self.commit_config();
                    self.show_toast(format!("{} reset", p.label()));
                }
            }
            HitZone::WiderPreset(i) => {
                self.cfg.wider_amount = WIDER_PRESETS[i];
                self.cfg.wider_enabled = true;
                self.commit_config();
            }
            HitZone::PanipMode(i) => {
                self.cfg.panip_mode = i as u8;
                self.cfg.panip_enabled = true;
                self.commit_config();
            }
            HitZone::PanipFlipL => {
                self.cfg.panip_flip_l = !self.cfg.panip_flip_l;
                self.cfg.panip_enabled = true;
                self.commit_config();
            }
            HitZone::PanipFlipR => {
                self.cfg.panip_flip_r = !self.cfg.panip_flip_r;
                self.cfg.panip_enabled = true;
                self.commit_config();
            }
            HitZone::PitchPreset(i) => {
                self.cfg.pitch_semitones = PITCH_PRESETS[i];
                self.cfg.pitch_enabled = true;
                self.commit_config();
            }
            HitZone::CGateHpfToggle => {
                self.cfg.cgate_hpf = !self.cfg.cgate_hpf;
                self.cfg.cgate_enabled = true;
                self.commit_config();
            }
            HitZone::CrystalHpfToggle => {
                self.cfg.crystal_hpf = !self.cfg.crystal_hpf;
                self.cfg.crystal_enabled = true;
                self.commit_config();
            }
            HitZone::FooterGithub => {
                open_url_in_browser("https://github.com/99f9/PhoenixStereo");
            }
            HitZone::AnnouncementLink => {
                if let Some(a) = self.visible_announcement() {
                    if let Some(url) = a.url.as_deref().filter(|u| !u.is_empty()) {
                        open_url_in_browser(url);
                    }
                }
            }
            HitZone::AnnouncementDismiss => {
                if let Some(a) = self.visible_announcement() {
                    if a.dismissible {
                        self.cfg.dismissed_announcement_id = a.id.clone();
                        self.commit_config();
                        unsafe { self.sync_with_owner() };
                    }
                }
            }
            HitZone::UpdPrimaryBtn => {
                crate::trigger_one_click_update();
                unsafe { self.render_layered(None) };
            }
            HitZone::UpdCheckBtn => {
                crate::trigger_update_check_async();
                self.show_toast("Checking GitHub releases...");
            }
            HitZone::UpdOpenBtn => {
                let url = self
                    .update_info
                    .as_ref()
                    .map(|u| u.release_url.as_str())
                    .unwrap_or(updater::GITHUB_RELEASES_URL);
                open_url_in_browser(url);
            }
            HitZone::UpdBackBtn => {
                self.update_screen = false;
                unsafe { self.sync_with_owner() };
                unsafe { self.render_layered(None) };
            }
        }
    }

    // -----------------------------------------------------------------------
    // Per-Pixel Anti-Aliased Layered Painting (UpdateLayeredWindow)
    // -----------------------------------------------------------------------

    unsafe fn render_layered(&mut self, dst_pos: Option<POINT>) {
        if self.hwnd.is_null() {
            return;
        }
        let (lw, lh) = self.current_size();
        let w = self.s(lw);
        let h = self.s(lh);
        if w <= 0 || h <= 0 {
            return;
        }
        let mem_dc = unsafe { self.backbuf.ensure(w, h) };
        if mem_dc.is_null() {
            return;
        }

        let p = self.pal();
        // 1. Clear entire canvas to 100% transparent (click-through outside active panels!)
        unsafe { self.backbuf.clear_transparent() };

        // 2. Draw outer rounded silhouettes ONLY (1px inset for uniform anti-aliased borders!)
        if self.is_minimized() {
            unsafe { fill_round_rect(mem_dc, 1, 1, w - 2, h - 2, self.s(p.win_r), p.hdr, p.hdr) };
        } else if self.is_fullscreen_announcement() || self.update_screen {
            unsafe { fill_round_rect(mem_dc, 1, 1, w - 2, h - 2, self.s(p.win_r), p.bg, p.bg) };
        } else {
            let ox = self.main_origin_x();
            let mh = self.main_panel_height();
            unsafe {
                fill_round_rect(
                    mem_dc,
                    self.s(ox) + 1,
                    1,
                    self.s(ox + PANEL_W) - 2,
                    self.s(mh) - 2,
                    self.s(p.win_r),
                    p.bg,
                    p.bg,
                );
            }
            if self.is_wing_visible() {
                let vx = self.wing_vis_x();
                let cw = self.cur_wing_w();
                let wh = self.active_wing_height();
                unsafe {
                    fill_round_rect(
                        mem_dc,
                        self.s(vx) + 1,
                        1,
                        self.s(vx + cw) - 2,
                        self.s(wh) - 2,
                        self.s(p.win_r),
                        p.bg,
                        p.bg,
                    );
                }
            }
        }
        unsafe { self.backbuf.capture_alpha_mask() };

        // 3. Paint interior UI (GDI ClearType text + GDI+ controls, knobs & curves)
        if self.is_minimized() {
            unsafe { self.paint_pill(mem_dc, w, h) };
        } else if self.is_fullscreen_announcement() {
            unsafe { self.paint_fullscreen_announcement(mem_dc, w, h) };
        } else if self.update_screen {
            unsafe { self.paint_updater_screen(mem_dc, w, h) };
        } else {
            unsafe { self.paint_main_and_wing(mem_dc, w, h) };
        }

        if let Some(toast) = self.active_toast() {
            if !self.is_minimized() {
                let ox = self.main_origin_x();
                let mh = self.main_panel_height();
                unsafe {
                    fill_round_rect(
                        mem_dc,
                        self.s(ox + 16),
                        self.s(mh - 34),
                        self.s(ox + PANEL_W - 16),
                        self.s(mh - 8),
                        self.s(6),
                        p.inset,
                        p.accent,
                    );
                    draw_text(
                        mem_dc,
                        toast,
                        self.s(ox + 20),
                        self.s(mh - 34),
                        self.s(ox + PANEL_W - 20),
                        self.s(mh - 8),
                        self.fonts.mono_small,
                        p.bright,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
            }
        }

        // 4. Finalize premultiplied alpha (fixes GDI DrawTextW zeroed alpha + clips strictly to rounded corners)
        unsafe { self.backbuf.apply_alpha_mask() };

        // 5. Stroke outer 1px anti-aliased rounded borders LAST (1px inset -> uniform 100% brightness on all 4 sides!)
        if self.is_minimized() {
            let bdr = if self.ultra_loud_active { p.hot } else { p.border };
            unsafe { stroke_round_rect(mem_dc, 1, 1, w - 2, h - 2, self.s(p.win_r), bdr) };
        } else if self.is_fullscreen_announcement() {
            unsafe { stroke_round_rect(mem_dc, 1, 1, w - 2, h - 2, self.s(p.win_r), p.accent) };
        } else if self.update_screen {
            unsafe { stroke_round_rect(mem_dc, 1, 1, w - 2, h - 2, self.s(p.win_r), p.border) };
        } else {
            let ox = self.main_origin_x();
            let mh = self.main_panel_height();
            let main_bdr = if self.ultra_loud_active { p.hot } else { p.border };
            unsafe {
                stroke_round_rect(
                    mem_dc,
                    self.s(ox) + 1,
                    1,
                    self.s(ox + PANEL_W) - 2,
                    self.s(mh) - 2,
                    self.s(p.win_r),
                    main_bdr,
                );
            }
            if self.is_wing_visible() {
                if let Some(plug) = self.open_plugin.or(self.last_rendered_plugin) {
                    let is_on = plug.is_enabled(&self.cfg);
                    let wbdr = if is_on {
                        mix_color(p.border, p.accent, 55, 100)
                    } else {
                        p.border_focus
                    };
                    let vx = self.wing_vis_x();
                    let cw = self.cur_wing_w();
                    let wh = Self::plugin_wing_height(plug);
                    unsafe {
                        stroke_round_rect(
                            mem_dc,
                            self.s(vx) + 1,
                            1,
                            self.s(vx + cw) - 2,
                            self.s(wh) - 2,
                            self.s(p.win_r),
                            wbdr,
                        );
                    }
                }
            }
        }
        unsafe { gp_cache_flush() };

        let sz = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER,
            BlendFlags: 0,
            SourceConstantAlpha: 248,
            AlphaFormat: AC_SRC_ALPHA,
        };
        let dst_ptr = dst_pos.as_ref().map(|p| p as *const POINT).unwrap_or(core::ptr::null());
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                core::ptr::null_mut(),
                dst_ptr,
                &sz,
                mem_dc,
                &src_pt,
                0,
                &blend,
                ULW_ALPHA,
            );
        }
    }

    unsafe fn paint_pill(&self, dc: HDC, w: i32, h: i32) {
        let p = self.pal();
        let (dot_col, badge) = self.status_info();
        let bg = if self.hover == HitZone::PillBody {
            p.hover
        } else {
            p.hdr
        };
        let bdr = if self.ultra_loud_active { p.hot } else { p.border };
        unsafe {
            fill_round_rect(dc, 0, 0, w - 1, h - 1, self.s(p.win_r), bg, bdr);
            fill_circle(dc, self.s(11), self.s(12), self.s(8), dot_col);
            draw_text(
                dc,
                "Phoenix",
                self.s(25),
                0,
                self.s(92),
                h,
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &badge,
                self.s(92),
                0,
                self.s(PILL_W - 10),
                h,
                self.fonts.mono_bold,
                dot_col,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_main_and_wing(&self, dc: HDC, _w: i32, _h: i32) {
        let p = self.pal();
        let ox = self.main_origin_x();
        let mh = self.main_panel_height();

        unsafe {
            // Main Panel card body + rounded top header (exterior clipped by per-pixel alpha mask;
            // crisp 1px rounded border stroked AFTER mask finalization!)
            fill_rect(dc, self.s(ox), 0, self.s(ox + PANEL_W), self.s(HDR_H), p.hdr);
            fill_rect(dc, self.s(ox), self.s(HDR_H), self.s(ox + PANEL_W), self.s(HDR_H) + 1, p.border);
        }

        // Header contents
        let (dot_col, badge) = self.status_info();
        unsafe {
            fill_circle(dc, self.s(ox + 12), self.s(15), self.s(7), dot_col);
            draw_text(
                dc,
                "Phoenix Stereo",
                self.s(ox + 25),
                0,
                self.s(ox + 124),
                self.s(HDR_H),
                self.fonts.title,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            fill_round_rect(
                dc,
                self.s(ox + 126),
                self.s(10),
                self.s(ox + 210),
                self.s(28),
                self.s(4),
                p.inset,
                mix_color(p.border, dot_col, 65, 100),
            );
            draw_text(
                dc,
                &badge,
                self.s(ox + 128),
                self.s(10),
                self.s(ox + 208),
                self.s(28),
                self.fonts.mono_bold,
                dot_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_hdr_btn(dc, ox + PANEL_W - 100, "◐", HitZone::HeaderThemeCycle, false);
            let has_upd = self.update_info.is_some();
            self.paint_hdr_btn(dc, ox + PANEL_W - 76, "⊟", HitZone::HeaderUpdater, has_upd);
            self.paint_hdr_btn(dc, ox + PANEL_W - 52, "─", HitZone::BtnMinimize, false);
            self.paint_hdr_btn(dc, ox + PANEL_W - 28, "×", HitZone::BtnHide, false);
        }

        // 1. Hero Row: `True Stereo` + `⚡ Ultra Loud` (title case + generous switch gap!)
        let st_bg = if self.cfg.enabled {
            mix_color(p.card, p.good, 13, 100)
        } else {
            p.card
        };
        let st_bdr = if self.cfg.enabled {
            mix_color(p.border, p.good, 58, 100)
        } else {
            p.border
        };
        let ul_bg = if self.ultra_loud_active {
            mix_color(p.card, p.hot, 18, 100)
        } else {
            p.card
        };
        let ul_bdr = if self.ultra_loud_active {
            mix_color(p.border, p.hot, 68, 100)
        } else {
            p.border
        };
        let br_str = if self.cfg.bitrate_kbps == 0 {
            "Auto".to_string()
        } else {
            format!("{}k", self.cfg.bitrate_kbps)
        };
        let st_sub = format!("{br_str} · {}", if self.cfg.force_celt { "CELT" } else { "OPUS" });
        let ul_sub = if self.ultra_loud_active { "Restaurer" } else { "1-Click Preset" };

        unsafe {
            // Left Hero Card
            fill_round_rect(
                dc,
                self.s(ox + 12),
                self.s(HERO_Y),
                self.s(ox + 156),
                self.s(HERO_Y + HERO_H),
                self.s(p.card_r),
                if self.hover == HitZone::HeroStereo { p.hover } else { st_bg },
                st_bdr,
            );
            draw_text(
                dc,
                "True Stereo",
                self.s(ox + 21),
                self.s(HERO_Y + 6),
                self.s(ox + 112),
                self.s(HERO_Y + 24),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &st_sub,
                self.s(ox + 21),
                self.s(HERO_Y + 24),
                self.s(ox + 114),
                self.s(HERO_Y + 40),
                self.fonts.mono_small,
                if self.cfg.enabled { p.good } else { p.muted },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, ox + 120, HERO_Y + 15, self.sw_stereo_t, p.good);

            // Right Hero Card (`⚡ Ultra Loud`, 10px clearance before switch!)
            fill_round_rect(
                dc,
                self.s(ox + 162),
                self.s(HERO_Y),
                self.s(ox + PANEL_W - 12),
                self.s(HERO_Y + HERO_H),
                self.s(p.card_r),
                if self.hover == HitZone::HeroUltraLoud { p.hover } else { ul_bg },
                ul_bdr,
            );
            draw_text(
                dc,
                "⚡ Ultra Loud",
                self.s(ox + 170),
                self.s(HERO_Y + 6),
                self.s(ox + 262),
                self.s(HERO_Y + 24),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                ul_sub,
                self.s(ox + 170),
                self.s(HERO_Y + 24),
                self.s(ox + 264),
                self.s(HERO_Y + 40),
                self.fonts.mono_small,
                if self.ultra_loud_active { p.hot } else { p.muted },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, ox + 270, HERO_Y + 15, self.sw_ultra_t, p.hot);
        }

        // 2. Live L/R Meter Card + WASAPI + Separated Mic Test Pill + Phase Correlation
        unsafe {
            fill_round_rect(
                dc,
                self.s(ox + 12),
                self.s(METER_Y),
                self.s(ox + PANEL_W - 12),
                self.s(METER_Y + METER_H),
                self.s(p.card_r),
                p.inset,
                p.border,
            );
            self.paint_meter_bar(dc, ox + 20, METER_Y + 8, "L", self.disp_l, self.peak_hold_l);
            self.paint_meter_bar(dc, ox + 20, METER_Y + 21, "R", self.disp_r, self.peak_hold_r);

            // WASAPI status (amber ONLY when warning!)
            let (w_txt, w_col) = if self.telemetry.wasapi.needs_warning() {
                ("⚠ Win Mic: 1ch MONO".to_string(), p.warn)
            } else if self.telemetry.wasapi.probed {
                ("● 2ch · 48 kHz".to_string(), p.muted)
            } else {
                ("● Checking mic...".to_string(), p.subtle)
            };
            draw_text(
                dc,
                &w_txt,
                self.s(ox + 20),
                self.s(METER_Y + 34),
                self.s(ox + 178),
                self.s(METER_Y + 50),
                self.fonts.mono_small,
                w_col,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );

            // Separated Mic Test pill (amber pulsing indicator when active!)
            let mt_on = self.cfg.mic_test_stereo;
            let mt_bg = if mt_on {
                mix_color(p.card, p.warn, 16, 100)
            } else if self.hover == HitZone::MeterMicTest {
                p.hover
            } else {
                p.card
            };
            let mt_bdr = if mt_on {
                mix_color(p.border, p.warn, 62, 100)
            } else {
                p.border
            };
            fill_round_rect(
                dc,
                self.s(ox + 182),
                self.s(METER_Y + 35),
                self.s(ox + 250),
                self.s(METER_Y + 49),
                self.s(4),
                mt_bg,
                mt_bdr,
            );
            let pulse_on = (self.anim_tick / 18) % 2 == 0;
            let mt_led = if mt_on {
                if pulse_on { p.warn } else { mix_color(p.warn, p.inset, 45, 100) }
            } else {
                p.subtle
            };
            fill_circle(dc, self.s(ox + 188), self.s(METER_Y + 40), self.s(4), mt_led);
            draw_text(
                dc,
                "Mic Test",
                self.s(ox + 195),
                self.s(METER_Y + 35),
                self.s(ox + 248),
                self.s(METER_Y + 49),
                self.fonts.mono_small,
                if mt_on { p.warn } else { p.muted },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Phase correlation
            let corr_txt = format!("Φ {:+.2}", self.telemetry.correlation);
            draw_text(
                dc,
                &corr_txt,
                self.s(ox + 252),
                self.s(METER_Y + 34),
                self.s(ox + PANEL_W - 18),
                self.s(METER_Y + 50),
                self.fonts.mono_small,
                p.muted,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // 3. `INSERT FX (x/7)` — NO "Wing Right" text! Clean 4 + 3 VST Rack tiles
        let active_fx = BuiltInPlugin::ALL
            .iter()
            .filter(|&&pl| pl.is_enabled(&self.cfg))
            .count();
        let fx_hdr = format!("INSERT FX ({active_fx}/7)");
        unsafe {
            draw_text(
                dc,
                &fx_hdr,
                self.s(ox + 14),
                self.s(FX_LABEL_Y),
                self.s(ox + 180),
                self.s(FX_LABEL_Y + 13),
                self.fonts.micro,
                p.subtle,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        for plug in BuiltInPlugin::ALL {
            let (l, t, r, b) = Self::plugin_tile_rect(ox, plug);
            let is_on = plug.is_enabled(&self.cfg);
            let is_focus = self.open_plugin == Some(plug);
            let is_hov = self.hover == HitZone::PluginChip(plug);
            let bg = if is_hov {
                p.hover
            } else if is_on {
                mix_color(p.card, p.accent, 11, 100)
            } else {
                p.card
            };
            let bdr = if is_focus {
                p.border_focus
            } else if is_on {
                mix_color(p.border, p.accent, 42, 100)
            } else {
                p.border
            };
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(l),
                    self.s(t),
                    self.s(r),
                    self.s(b),
                    self.s(p.btn_r),
                    bg,
                    bdr,
                );
                // Top 2px accent bar ONLY when DSP ON (cleanly distinguishes ON from Focused!)
                if is_on {
                    fill_rect(
                        dc,
                        self.s(l + 4),
                        self.s(t + 1),
                        self.s(r - 4),
                        self.s(t + 3),
                        p.accent,
                    );
                }
                let led_col = if is_on { p.accent_hi } else { p.track_off };
                fill_circle(dc, self.s((l + r) / 2 - 2), self.s(t + 7), self.s(5), led_col);
                draw_text(
                    dc,
                    plug.short_label(),
                    self.s(l + 2),
                    self.s(t + 14),
                    self.s(r - 2),
                    self.s(b - 2),
                    self.fonts.bold,
                    if is_on || is_focus { p.bright } else { p.muted },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // 4. `MASTER CHAIN` — 3 Sleek Exclusive Accordions (borderless summaries + smooth height!)
        unsafe {
            draw_text(
                dc,
                "MASTER CHAIN",
                self.s(ox + 14),
                self.s(CHAIN_LABEL_Y),
                self.s(ox + 160),
                self.s(CHAIN_LABEL_Y + 13),
                self.fonts.micro,
                p.subtle,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        for acc in Accordion::ALL {
            unsafe { self.paint_accordion(dc, ox, acc) };
        }

        // 5. Optional Banner Announcement
        if self.has_banner_announcement() {
            unsafe { self.paint_banner_announcement(dc, ox, mh - FOOTER_H - ANNOUNCEMENT_EXTRA_H - 2) };
        }

        // 6. Discreet Secondary Grey Footer (brightens ONLY on hover!)
        let gh_col = if self.hover == HitZone::FooterGithub {
            p.text
        } else {
            p.subtle
        };
        let meta_txt = format!("v{} · {} · Alt+Shift+S", env!("CARGO_PKG_VERSION"), self.cfg.ui_theme.short_label());
        unsafe {
            fill_rect(
                dc,
                self.s(ox + 12),
                self.s(mh - FOOTER_H),
                self.s(ox + PANEL_W - 12),
                self.s(mh - FOOTER_H) + 1,
                p.border,
            );
            draw_text(
                dc,
                "by 99f9 · github.com/99f9",
                self.s(ox + 14),
                self.s(mh - FOOTER_H + 4),
                self.s(ox + 174),
                self.s(mh - 6),
                self.fonts.small,
                gh_col,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &meta_txt,
                self.s(ox + 174),
                self.s(mh - FOOTER_H + 4),
                self.s(ox + PANEL_W - 14),
                self.s(mh - 6),
                self.fonts.mono_small,
                p.subtle,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // 7. Adaptive-Height Floating VST Plugin Wing
        if self.is_wing_visible() {
            if let Some(plug) = self.open_plugin.or(self.last_rendered_plugin) {
                unsafe { self.paint_vst_wing(dc, plug) };
            }
        }
    }

    unsafe fn paint_hdr_btn(&self, dc: HDC, x: i32, sym: &str, zone: HitZone, accent_dot: bool) {
        let p = self.pal();
        let hov = self.hover == zone;
        if hov {
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(x),
                    self.s(8),
                    self.s(x + 22),
                    self.s(30),
                    self.s(4),
                    p.hover,
                    p.hover,
                );
            }
        }
        unsafe {
            draw_text(
                dc,
                sym,
                self.s(x),
                self.s(8),
                self.s(x + 22),
                self.s(30),
                self.fonts.bold,
                if hov { p.bright } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if accent_dot {
                fill_circle(dc, self.s(x + 15), self.s(9), self.s(5), p.accent_hi);
            }
        }
    }

    unsafe fn paint_switch(&self, dc: HDC, x: i32, y: i32, t: f32, on_col: COLORREF) {
        let p = self.pal();
        let track_col = lerp_color(p.track_off, on_col, t);
        let w = 28;
        let h = 16;
        unsafe {
            fill_round_rect(
                dc,
                self.s(x),
                self.s(y),
                self.s(x + w),
                self.s(y + h),
                self.s(8),
                track_col,
                track_col,
            );
            let knob_x = x as f32 + 2.0 + t * 12.0;
            fill_circle(
                dc,
                self.s(knob_x.round() as i32),
                self.s(y + 2),
                self.s(12),
                COL_WHITE,
            );
        }
    }

    unsafe fn paint_meter_bar(&self, dc: HDC, x: i32, y: i32, ch: &str, lvl: f32, hold: f32) {
        let p = self.pal();
        let bar_x = x + 14;
        let bar_w = PANEL_W - 40 - 14;
        let bar_h = 6;
        unsafe {
            draw_text(
                dc,
                ch,
                self.s(x),
                self.s(y - 3),
                self.s(x + 12),
                self.s(y + 10),
                self.fonts.mono_bold,
                p.muted,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            fill_round_rect(
                dc,
                self.s(bar_x),
                self.s(y),
                self.s(bar_x + bar_w),
                self.s(y + bar_h),
                self.s(3),
                rgb(0x1B, 0x1E, 0x26),
                rgb(0x1B, 0x1E, 0x26),
            );
            let fw = ((bar_w as f32) * lvl.clamp(0.0, 1.0)).round() as i32;
            if fw > 2 {
                let col = if lvl > 0.90 {
                    p.hot
                } else if lvl > 0.72 {
                    p.warn
                } else {
                    p.good
                };
                fill_round_rect(
                    dc,
                    self.s(bar_x),
                    self.s(y),
                    self.s(bar_x + fw),
                    self.s(y + bar_h),
                    self.s(3),
                    col,
                    col,
                );
            }
            if hold > 0.03 {
                let hx = bar_x + ((bar_w as f32) * hold.clamp(0.0, 1.0)).round() as i32;
                fill_rect(
                    dc,
                    self.s(hx.min(bar_x + bar_w - 2)),
                    self.s(y),
                    self.s(hx.min(bar_x + bar_w - 2) + 2),
                    self.s(y + bar_h),
                    COL_WHITE,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Accordions (Borderless Summaries + Animated Clipping + Bipolar Sliders)
    // -----------------------------------------------------------------------

    unsafe fn paint_accordion(&self, dc: HDC, ox: i32, acc: Accordion) {
        let p = self.pal();
        let hy = self.acc_header_y(acc);
        let t = ease_out_cubic(self.acc_anim[acc.idx()]);
        let vis_bh = ((acc.body_height() as f32) * t).round() as i32;
        let is_open = self.open_acc == Some(acc);
        let (sum_txt, is_active, is_hot) = self.acc_summary(acc);

        // Strict color rule: neutral grey border when open & OFF (NEVER red when LOUD is OFF!)
        let bdr = if is_open {
            if is_hot {
                mix_color(p.border, p.hot, 62, 100)
            } else if is_active {
                mix_color(p.border, p.accent, 55, 100)
            } else {
                p.border_focus
            }
        } else {
            p.border
        };
        let hdr_bg = if self.hover == HitZone::AccHeader(acc) {
            p.hover
        } else {
            p.card
        };
        let led_col = if is_hot {
            p.hot
        } else if is_active {
            p.accent
        } else {
            p.track_off
        };
        let sum_col = if is_hot {
            p.hot
        } else if is_active {
            p.accent_hi
        } else {
            p.subtle
        };

        unsafe {
            fill_round_rect(
                dc,
                self.s(ox + 12),
                self.s(hy),
                self.s(ox + PANEL_W - 12),
                self.s(hy + ACC_HDR_H + vis_bh),
                self.s(p.card_r),
                p.card,
                bdr,
            );
            if self.hover == HitZone::AccHeader(acc) {
                fill_round_rect(
                    dc,
                    self.s(ox + 13),
                    self.s(hy + 1),
                    self.s(ox + PANEL_W - 13),
                    self.s(hy + ACC_HDR_H - 1),
                    self.s(p.card_r - 1),
                    hdr_bg,
                    hdr_bg,
                );
            }
            fill_circle(dc, self.s(ox + 22), self.s(hy + 12), self.s(6), led_col);
            draw_text(
                dc,
                acc.title(),
                self.s(ox + 34),
                self.s(hy),
                self.s(ox + 186),
                self.s(hy + ACC_HDR_H),
                self.fonts.bold,
                if is_open || is_active { p.bright } else { p.text },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            // Borderless right-aligned monospace summary (zero "box inside box"!)
            draw_text(
                dc,
                &sum_txt,
                self.s(ox + 186),
                self.s(hy),
                self.s(ox + PANEL_W - 34),
                self.s(hy + ACC_HDR_H),
                self.fonts.mono,
                sum_col,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                if is_open { "▴" } else { "▾" },
                self.s(ox + PANEL_W - 30),
                self.s(hy),
                self.s(ox + PANEL_W - 16),
                self.s(hy + ACC_HDR_H),
                self.fonts.small,
                if is_open { p.text } else { p.subtle },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            if vis_bh > 4 {
                let by = hy + ACC_HDR_H;
                let saved = SaveDC(dc);
                IntersectClipRect(
                    dc,
                    self.s(ox + 12),
                    self.s(by),
                    self.s(ox + PANEL_W - 12),
                    self.s(by + vis_bh),
                );
                // Flush cached GpGraphics so GDI+ inherits the new clip region cleanly!
                gp_cache_flush();
                // Flat-top, rounded-bottom fill -> ZERO upward bleed into accordion header!
                let body_bg = mix_color(p.card, p.inset, 52, 100);
                fill_bottom_round_rect(
                    dc,
                    self.s(ox + 13),
                    self.s(by),
                    self.s(ox + PANEL_W - 13),
                    self.s(by + vis_bh - 1),
                    self.s(p.card_r - 1),
                    body_bg,
                );
                fill_rect(
                    dc,
                    self.s(ox + 13),
                    self.s(by),
                    self.s(ox + PANEL_W - 13),
                    self.s(by) + 1,
                    p.border,
                );
                match acc {
                    Accordion::Volume => self.paint_acc_volume(dc, ox, by),
                    Accordion::Loud => self.paint_acc_loud(dc, ox, by),
                    Accordion::Opus => self.paint_acc_opus(dc, ox, by),
                }
                gp_cache_flush();
                RestoreDC(dc, saved);
                // Re-stroke accordion rounded border cleanly on top of body
                stroke_round_rect(
                    dc,
                    self.s(ox + 12),
                    self.s(hy),
                    self.s(ox + PANEL_W - 12),
                    self.s(hy + ACC_HDR_H + vis_bh),
                    self.s(p.card_r),
                    bdr,
                );
            }
        }
    }

    unsafe fn paint_slider(
        &self,
        dc: HDC,
        x0: i32,
        x1: i32,
        y: i32,
        val: f32,
        min: f32,
        max: f32,
        bipolar: bool,
        fill_col: COLORREF,
        dimmed: bool,
    ) {
        let p = self.pal();
        let norm = ((val - min) / (max - min).max(1e-5)).clamp(0.0, 1.0);
        let cy = y + 10;
        let trk_col = rgb(0x25, 0x29, 0x34);
        let col = if dimmed { mix_color(fill_col, p.card, 58, 100) } else { fill_col };
        let thumb_col = if dimmed { p.muted } else { COL_WHITE };

        unsafe {
            fill_round_rect(
                dc,
                self.s(x0),
                self.s(cy - 2),
                self.s(x1),
                self.s(cy + 2),
                self.s(2),
                trk_col,
                trk_col,
            );
            let tx = x0 + ((x1 - x0) as f32 * norm).round() as i32;
            if bipolar {
                let z_norm = ((0.0 - min) / (max - min)).clamp(0.0, 1.0);
                let zx = x0 + ((x1 - x0) as f32 * z_norm).round() as i32;
                // Center zero tick
                fill_rect(dc, self.s(zx), self.s(cy - 5), self.s(zx) + 1, self.s(cy + 5), p.subtle);
                let fl = zx.min(tx);
                let fr = zx.max(tx);
                if fr - fl > 1 {
                    fill_round_rect(
                        dc,
                        self.s(fl),
                        self.s(cy - 2),
                        self.s(fr),
                        self.s(cy + 2),
                        self.s(2),
                        col,
                        col,
                    );
                }
            } else if tx - x0 > 2 {
                fill_round_rect(
                    dc,
                    self.s(x0),
                    self.s(cy - 2),
                    self.s(tx),
                    self.s(cy + 2),
                    self.s(2),
                    col,
                    col,
                );
            }
            fill_circle(dc, self.s(tx - 5), self.s(cy - 5), self.s(11), thumb_col);
        }
    }

    unsafe fn paint_seg_btn(
        &self,
        dc: HDC,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        label: &str,
        active: bool,
        hot: bool,
        dimmed: bool,
        hovered: bool,
    ) {
        let p = self.pal();
        let accent = if hot { p.hot } else { p.accent };
        let (bg, bdr, fg) = if active {
            if dimmed {
                // Keep selected preset visibly framed even when module is OFF!
                (mix_color(p.inset, p.card, 40, 100), p.border_focus, p.muted)
            } else {
                (mix_color(p.inset, accent, 18, 100), mix_color(p.border, accent, 68, 100), p.bright)
            }
        } else if hovered {
            (p.hover, p.border_focus, p.bright)
        } else {
            (p.inset, p.border, if dimmed { p.subtle } else { p.muted })
        };
        unsafe {
            fill_round_rect(dc, self.s(x), self.s(y), self.s(x + w), self.s(y + h), self.s(p.btn_r), bg, bdr);
            draw_text(
                dc,
                label,
                self.s(x + 2),
                self.s(y),
                self.s(x + w - 2),
                self.s(y + h),
                self.fonts.mono_bold,
                fg,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_acc_volume(&self, dc: HDC, ox: i32, by: i32) {
        let p = self.pal();
        let g = self.cfg.gain_db;
        let col = if g >= 18 || self.cfg.hard_clip { p.hot } else { p.accent };
        unsafe {
            draw_text(
                dc,
                "Gain",
                self.s(ox + 20),
                self.s(by + 8),
                self.s(ox + 64),
                self.s(by + 28),
                self.fonts.normal,
                p.text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_slider(
                dc,
                ox + 68,
                ox + 250,
                by + 8,
                g as f32,
                MIN_GAIN_DB as f32,
                MAX_GAIN_DB as f32,
                true,
                col,
                false,
            );
            let g_txt = format!("{:+} dB", g);
            draw_text(
                dc,
                &g_txt,
                self.s(ox + 252),
                self.s(by + 8),
                self.s(ox + PANEL_W - 18),
                self.s(by + 28),
                self.fonts.mono_bold,
                if g >= 18 { p.hot } else { p.bright },
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            const GW: [i32; 5] = [52, 52, 53, 52, 53]; // 278 exact
            let mut gx = ox + 20;
            for (i, &w) in GW.iter().enumerate() {
                self.paint_seg_btn(
                    dc,
                    gx,
                    by + 38,
                    w,
                    23,
                    GAIN_LABELS[i],
                    g == GAIN_PRESETS[i],
                    GAIN_PRESETS[i] >= 18,
                    false,
                    self.hover == HitZone::GainPreset(i),
                );
                gx += w + 4;
            }
            self.paint_seg_btn(
                dc,
                ox + 20,
                by + 68,
                136,
                25,
                "Soft Limiter",
                !self.cfg.hard_clip,
                false,
                false,
                self.hover == HitZone::ClipSoft,
            );
            self.paint_seg_btn(
                dc,
                ox + 162,
                by + 68,
                136,
                25,
                "Hard Clip",
                self.cfg.hard_clip,
                true,
                false,
                self.hover == HitZone::ClipHard,
            );
        }
    }

    unsafe fn paint_acc_loud(&self, dc: HDC, ox: i32, by: i32) {
        let p = self.pal();
        let on = self.cfg.loudmic_enabled;
        let dim = !on;
        unsafe {
            // Single clean header row (no duplicate title!)
            draw_text(
                dc,
                "Engine Power & Opus Boost",
                self.s(ox + 20),
                self.s(by + 6),
                self.s(ox + 250),
                self.s(by + 26),
                self.fonts.bold,
                if on { p.bright } else { p.muted },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, ox + PANEL_W - 48, by + 9, self.sw_loud_t, p.hot);

            // Opus Boost presets (1x..20x)
            const BW: [i32; 5] = [52, 52, 53, 52, 53]; // 278 exact
            let mut bx = ox + 20;
            for (i, &w) in BW.iter().enumerate() {
                let act = self.cfg.gate_boost_x == GATE_BOOST_PRESETS[i];
                self.paint_seg_btn(
                    dc,
                    bx,
                    by + 34,
                    w,
                    22,
                    GATE_BOOST_LABELS[i],
                    act,
                    GATE_BOOST_PRESETS[i] > 1,
                    dim,
                    self.hover == HitZone::LoudBoostPreset(i),
                );
                bx += w + 4;
            }

            // 4 micro-LED toggleable sliders (clean unboxed text + LED dot!)
            let stages: [(&str, bool, u8); 4] = [
                ("Ear Focus", self.cfg.loud_ear_focus, self.cfg.loud_ear_focus_amt),
                ("Maximize", self.cfg.loud_maximizer, self.cfg.loud_max_amount),
                ("3B OTT", self.cfg.loud_ott, self.cfg.loud_ott_amount),
                ("Tube Sat", self.cfg.loud_saturator, self.cfg.loud_sat_drive),
            ];
            for (i, (lbl, st_on, val)) in stages.iter().enumerate() {
                let sy = by + 64 + i as i32 * 26;
                let stage_dim = dim || !*st_on;
                let led_c = if !stage_dim { p.hot } else { p.track_off };
                fill_circle(dc, self.s(ox + 20), self.s(sy + 8), self.s(5), led_c);
                draw_text(
                    dc,
                    lbl,
                    self.s(ox + 29),
                    self.s(sy),
                    self.s(ox + 92),
                    self.s(sy + 21),
                    self.fonts.small,
                    if stage_dim { p.subtle } else { p.text },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_slider(
                    dc,
                    ox + 96,
                    ox + 254,
                    sy,
                    *val as f32,
                    0.0,
                    100.0,
                    false,
                    p.hot,
                    stage_dim,
                );
                let vtxt = format!("{val}%");
                draw_text(
                    dc,
                    &vtxt,
                    self.s(ox + 258),
                    self.s(sy),
                    self.s(ox + PANEL_W - 18),
                    self.s(sy + 21),
                    self.fonts.mono_small,
                    if stage_dim { p.subtle } else { p.bright },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            // 3 sub-chips: Presence, Mid Punch, Raw APM (278 exact)
            let subs = [
                ("Presence", self.cfg.loud_presence),
                ("Mid Punch", self.cfg.loud_mid_boost),
                ("Raw APM", self.cfg.loud_raw_apm),
            ];
            let cw = 90;
            for (i, (lbl, act)) in subs.iter().enumerate() {
                let x = ox + 20 + i as i32 * (cw + 4);
                self.paint_seg_btn(
                    dc,
                    x,
                    by + 170,
                    cw,
                    22,
                    lbl,
                    *act,
                    true,
                    dim,
                    self.hover == HitZone::LoudSubChip(i),
                );
            }
        }
    }

    unsafe fn paint_acc_opus(&self, dc: HDC, ox: i32, by: i32) {
        let p = self.pal();
        unsafe {
            // 6 Bitrate presets
            let bw = 43;
            for i in 0..6 {
                let x = ox + 20 + i as i32 * (bw + 4);
                self.paint_seg_btn(
                    dc,
                    x,
                    by + 8,
                    bw,
                    22,
                    BITRATE_LABELS[i],
                    self.cfg.bitrate_kbps == BITRATE_PRESETS[i],
                    BITRATE_PRESETS[i] == 510,
                    false,
                    self.hover == HitZone::BitratePreset(i),
                );
            }

            // 2x4 balanced dark LED chips (NO neon green wall!)
            let flags = [
                self.cfg.cbr,
                self.cfg.force_celt,
                self.cfg.music_signal,
                self.cfg.fullband,
                self.cfg.disable_dtx,
                self.cfg.complexity >= 10 && self.cfg.lsb_depth >= 24,
                self.cfg.apm_stereo_guard,
                self.cfg.voice_msg_stereo,
            ];
            let cw = 136;
            for i in 0..8 {
                let col = (i % 2) as i32;
                let row = (i / 2) as i32;
                let x = ox + 20 + col * (cw + 6);
                let y = by + 38 + row * 28;
                let on = flags[i];
                let hov = self.hover == HitZone::OpusFlag(i);
                let bg = if hov {
                    p.hover
                } else if on {
                    mix_color(p.inset, p.good, 13, 100)
                } else {
                    p.inset
                };
                let bdr = if on {
                    mix_color(p.border, p.good, 52, 100)
                } else {
                    p.border
                };
                fill_round_rect(dc, self.s(x), self.s(y), self.s(x + cw), self.s(y + 23), self.s(5), bg, bdr);
                fill_circle(
                    dc,
                    self.s(x + 8),
                    self.s(y + 9),
                    self.s(5),
                    if on { p.good } else { p.track_off },
                );
                draw_text(
                    dc,
                    OPUS_FLAG_LABELS[i],
                    self.s(x + 18),
                    self.s(y),
                    self.s(x + cw - 4),
                    self.s(y + 23),
                    self.fonts.small,
                    if on { p.bright } else { p.muted },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            // Utility row: separated Mic Test 2ch (amber) + Sound Settings
            let mt_on = self.cfg.mic_test_stereo;
            let mt_bg = if self.hover == HitZone::OpusMicTest {
                p.hover
            } else if mt_on {
                mix_color(p.inset, p.warn, 16, 100)
            } else {
                p.inset
            };
            let mt_bdr = if mt_on {
                mix_color(p.border, p.warn, 62, 100)
            } else {
                p.border
            };
            fill_round_rect(dc, self.s(ox + 20), self.s(by + 154), self.s(ox + 156), self.s(by + 178), self.s(5), mt_bg, mt_bdr);
            fill_circle(dc, self.s(ox + 28), self.s(by + 164), self.s(5), if mt_on { p.warn } else { p.track_off });
            draw_text(
                dc,
                if mt_on { "Mic Test 2ch ON" } else { "Mic Test 2ch OFF" },
                self.s(ox + 38),
                self.s(by + 154),
                self.s(ox + 152),
                self.s(by + 178),
                self.fonts.small,
                if mt_on { p.warn } else { p.muted },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let ss_hov = self.hover == HitZone::SoundSettingsBtn;
            fill_round_rect(
                dc,
                self.s(ox + 162),
                self.s(by + 154),
                self.s(ox + PANEL_W - 20),
                self.s(by + 178),
                self.s(5),
                if ss_hov { p.hover } else { p.inset },
                if ss_hov { p.border_focus } else { p.border },
            );
            draw_text(
                dc,
                "⚙ Sound Settings",
                self.s(ox + 164),
                self.s(by + 154),
                self.s(ox + PANEL_W - 22),
                self.s(by + 178),
                self.fonts.small,
                if ss_hov { p.bright } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Floating Adaptive-Height VST Plugin Wing + GDI+ Rotary Knobs + Curves
    // -----------------------------------------------------------------------

    unsafe fn paint_vst_wing(&self, dc: HDC, plug: BuiltInPlugin) {
        let p = self.pal();
        let wx = self.wing_origin_x();
        let vx_clip = self.wing_vis_x();
        let cw = self.cur_wing_w();
        let wh = Self::plugin_wing_height(plug);
        let is_on = plug.is_enabled(&self.cfg);

        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, self.s(vx_clip), 0, self.s(vx_clip + cw), self.s(wh));
            gp_cache_flush();

            fill_rect(dc, self.s(wx), 0, self.s(wx + WING_W), self.s(HDR_H), p.hdr);
            fill_rect(dc, self.s(wx), self.s(HDR_H), self.s(wx + WING_W), self.s(HDR_H) + 1, p.border);

            // Header: LED + VST name + subtitle + Power switch + Close button
            fill_circle(
                dc,
                self.s(wx + 11),
                self.s(15),
                self.s(6),
                if is_on { p.accent_hi } else { p.track_off },
            );
            draw_text(
                dc,
                plug.label(),
                self.s(wx + 23),
                self.s(4),
                self.s(wx + 196),
                self.s(21),
                self.fonts.title,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                plug.subtitle(),
                self.s(wx + 23),
                self.s(20),
                self.s(wx + 196),
                self.s(34),
                self.fonts.micro,
                p.muted,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, wx + WING_W - 62, 11, self.sw_wing_t, p.accent);
            self.paint_hdr_btn(dc, wx + WING_W - 28, "×", HitZone::WingClose, false);

            // 64px GDI+ Studio Visualizer Screen
            let vx = wx + 12;
            let vy = 48;
            let vw = WING_W - 24;
            let vh = 64;
            fill_round_rect(
                dc,
                self.s(vx),
                self.s(vy),
                self.s(vx + vw),
                self.s(vy + vh),
                self.s(7),
                p.inset,
                p.border,
            );
            self.paint_wing_visualizer(dc, plug, vx, vy, vw, vh, is_on);

            // Interactive VST Rotary Potentiometers
            for ks in self.knob_specs_for_plugin(plug) {
                self.paint_rotary_knob(dc, ks, is_on);
            }

            // Plugin-specific presets / switches below knobs (generous vertical clearance!)
            let dim = !is_on;
            match plug {
                BuiltInPlugin::Wider => {
                    let bw = 59;
                    for i in 0..4 {
                        let x = wx + 12 + i as i32 * (bw + 4);
                        let lbl = format!("{}%", WIDER_PRESETS[i]);
                        self.paint_seg_btn(
                            dc,
                            x,
                            222,
                            bw,
                            24,
                            &lbl,
                            self.cfg.wider_amount == WIDER_PRESETS[i],
                            false,
                            dim,
                            self.hover == HitZone::WiderPreset(i),
                        );
                    }
                }
                BuiltInPlugin::Panipulator => {
                    const MW: [i32; 3] = [79, 80, 79]; // 248 exact
                    for (i, m) in PanipulatorMode::ALL.iter().enumerate() {
                        let col = i % 3;
                        let row = (i / 3) as i32;
                        let mut x = wx + 12;
                        for &w in &MW[..col] {
                            x += w + 5;
                        }
                        let y = 216 + row * 28;
                        self.paint_seg_btn(
                            dc,
                            x,
                            y,
                            MW[col],
                            23,
                            m.label(),
                            self.cfg.panip_mode == i as u8,
                            false,
                            dim,
                            self.hover == HitZone::PanipMode(i),
                        );
                    }
                    self.paint_seg_btn(
                        dc,
                        wx + 12,
                        278,
                        121,
                        25,
                        "Ø Flip Left",
                        self.cfg.panip_flip_l,
                        true,
                        dim,
                        self.hover == HitZone::PanipFlipL,
                    );
                    self.paint_seg_btn(
                        dc,
                        wx + 139,
                        278,
                        121,
                        25,
                        "Ø Flip Right",
                        self.cfg.panip_flip_r,
                        true,
                        dim,
                        self.hover == HitZone::PanipFlipR,
                    );
                }
                BuiltInPlugin::PitchProof => {
                    const PW: [i32; 5] = [46, 46, 48, 46, 46]; // 248 exact
                    let mut x = wx + 12;
                    for (i, &w) in PW.iter().enumerate() {
                        let v = PITCH_PRESETS[i];
                        let lbl = if v > 0 { format!("+{v}") } else { format!("{v}") };
                        self.paint_seg_btn(
                            dc,
                            x,
                            220,
                            w,
                            24,
                            &lbl,
                            self.cfg.pitch_semitones == v,
                            false,
                            dim,
                            self.hover == HitZone::PitchPreset(i),
                        );
                        x += w + 4;
                    }
                }
                BuiltInPlugin::CleanGate => {
                    self.paint_seg_btn(
                        dc,
                        wx + 12,
                        298,
                        WING_W - 24,
                        24,
                        if self.cfg.cgate_hpf { "● HPF 80 Hz Rumble Filter ON" } else { "HPF 80 Hz Rumble Filter OFF" },
                        self.cfg.cgate_hpf,
                        false,
                        dim,
                        self.hover == HitZone::CGateHpfToggle,
                    );
                }
                BuiltInPlugin::Crystal => {
                    self.paint_seg_btn(
                        dc,
                        wx + 12,
                        222,
                        WING_W - 24,
                        24,
                        if self.cfg.crystal_hpf { "● HPF 80 Hz Clarity Cut ON" } else { "HPF 80 Hz Clarity Cut OFF" },
                        self.cfg.crystal_hpf,
                        false,
                        dim,
                        self.hover == HitZone::CrystalHpfToggle,
                    );
                }
                _ => {}
            }

            // Compact VST Wing Footer (no redundant "Auto-docked" text!)
            fill_rect(
                dc,
                self.s(wx + 12),
                self.s(wh - 32),
                self.s(wx + WING_W - 12),
                self.s(wh - 32) + 1,
                p.border,
            );
            draw_text(
                dc,
                "Drag ↕ · Wheel · Dbl-click = 0",
                self.s(wx + 12),
                self.s(wh - 28),
                self.s(wx + WING_W - 76),
                self.s(wh - 6),
                self.fonts.mono_small,
                p.subtle,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let rst_hov = self.hover == HitZone::WingReset;
            fill_round_rect(
                dc,
                self.s(wx + WING_W - 68),
                self.s(wh - 26),
                self.s(wx + WING_W - 12),
                self.s(wh - 8),
                self.s(4),
                if rst_hov { p.hover } else { p.inset },
                if rst_hov { p.border_focus } else { p.border },
            );
            draw_text(
                dc,
                "↺ Reset",
                self.s(wx + WING_W - 68),
                self.s(wh - 26),
                self.s(wx + WING_W - 12),
                self.s(wh - 8),
                self.fonts.mono_small,
                if rst_hov { p.bright } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            gp_cache_flush();
            RestoreDC(dc, saved);
        }
    }

    unsafe fn paint_rotary_knob(&self, dc: HDC, ks: KnobSpec, enabled: bool) {
        let p = self.pal();
        let val = self.knob_value(ks.kind);
        let (lbl, vtxt) = self.knob_label_and_text(ks.kind);
        let norm = ((val - ks.min) as f32 / (ks.max - ks.min).max(1) as f32).clamp(0.0, 1.0);
        let hovered = self.hover == HitZone::Knob(ks.kind);
        let dragging = matches!(self.dragging_knob, Some((k, _, _, _, _)) if k == ks.kind);

        let cx = self.s(ks.cx) as f32;
        let cy = self.s(ks.cy) as f32;
        let r_arc = self.s(ks.dia) as f32 * 0.48;
        let r_body = self.s(ks.dia) as f32 * 0.36;
        let arc_w = (self.s(3) as f32).max(2.6);

        let start_deg = 135.0f32; // GDI+ 0° = 3 o'clock, clockwise: 135° = bottom-left, 270° = 12 o'clock, 405° = bottom-right
        let val_deg = start_deg + norm * 270.0;
        let zero_norm = ((0 - ks.min) as f32 / (ks.max - ks.min).max(1) as f32).clamp(0.0, 1.0);
        let zero_deg = start_deg + zero_norm * 270.0;

        let arc_col = if !enabled {
            rgb(0x4E, 0x54, 0x64)
        } else if dragging || hovered {
            p.accent_hi
        } else {
            p.accent
        };
        let body_fill = if enabled {
            rgb(0x23, 0x26, 0x30)
        } else {
            rgb(0x1B, 0x1D, 0x24)
        };
        let body_ring = if dragging {
            p.accent_hi
        } else if hovered {
            p.border_focus
        } else {
            rgb(0x3F, 0x45, 0x55)
        };
        let ptr_col = if enabled { COL_WHITE } else { p.muted };

        unsafe {
            with_gp_graphics(dc, |g| {
                // 270° background arc track
                let mut pen_bg: GpPen = core::ptr::null_mut();
                if GdipCreatePen1(colorref_to_argb(rgb(0x25, 0x29, 0x34), 255), arc_w, GP_UNIT_PIXEL, &mut pen_bg) == 0 && !pen_bg.is_null() {
                    GdipSetPenStartCap(pen_bg, GP_LINE_CAP_ROUND);
                    GdipSetPenEndCap(pen_bg, GP_LINE_CAP_ROUND);
                    GdipDrawArc(g, pen_bg, cx - r_arc, cy - r_arc, r_arc * 2.0, r_arc * 2.0, start_deg, 270.0);
                    GdipDeletePen(pen_bg);
                }

                // Bipolar center zero tick mark
                if ks.bipolar {
                    let zr = zero_deg.to_radians();
                    let mut pen_z: GpPen = core::ptr::null_mut();
                    if GdipCreatePen1(colorref_to_argb(p.subtle, 220), 1.4, GP_UNIT_PIXEL, &mut pen_z) == 0 && !pen_z.is_null() {
                        GdipDrawLine(
                            g,
                            pen_z,
                            cx + (r_arc - 3.5) * zr.cos(),
                            cy + (r_arc - 3.5) * zr.sin(),
                            cx + (r_arc + 3.5) * zr.cos(),
                            cy + (r_arc + 3.5) * zr.sin(),
                        );
                        GdipDeletePen(pen_z);
                    }
                }

                // Active value arc (from center if bipolar, else from start_deg)
                let (a_start, a_sweep) = if ks.bipolar {
                    (zero_deg, val_deg - zero_deg)
                } else {
                    (start_deg, val_deg - start_deg)
                };
                if a_sweep.abs() > 1.0 {
                    let mut pen_act: GpPen = core::ptr::null_mut();
                    if GdipCreatePen1(colorref_to_argb(arc_col, if enabled { 255 } else { 150 }), arc_w, GP_UNIT_PIXEL, &mut pen_act) == 0 && !pen_act.is_null() {
                        GdipSetPenStartCap(pen_act, GP_LINE_CAP_ROUND);
                        GdipSetPenEndCap(pen_act, GP_LINE_CAP_ROUND);
                        GdipDrawArc(g, pen_act, cx - r_arc, cy - r_arc, r_arc * 2.0, r_arc * 2.0, a_start, a_sweep);
                        GdipDeletePen(pen_act);
                    }
                }

                // Metallic VST knob cap body + subtle inner rim
                let mut br: GpBrush = core::ptr::null_mut();
                if GdipCreateSolidFill(colorref_to_argb(body_fill, 255), &mut br) == 0 && !br.is_null() {
                    GdipFillEllipse(g, br, cx - r_body, cy - r_body, r_body * 2.0, r_body * 2.0);
                    GdipDeleteBrush(br);
                }
                let mut pen_ring: GpPen = core::ptr::null_mut();
                if GdipCreatePen1(colorref_to_argb(body_ring, 255), 1.3, GP_UNIT_PIXEL, &mut pen_ring) == 0 && !pen_ring.is_null() {
                    GdipDrawEllipse(g, pen_ring, cx - r_body, cy - r_body, r_body * 2.0, r_body * 2.0);
                    GdipDeletePen(pen_ring);
                }

                // White rotary indicator notch
                let rad = val_deg.to_radians();
                let mut pen_ptr: GpPen = core::ptr::null_mut();
                if GdipCreatePen1(colorref_to_argb(ptr_col, 255), 2.1, GP_UNIT_PIXEL, &mut pen_ptr) == 0 && !pen_ptr.is_null() {
                    GdipSetPenStartCap(pen_ptr, GP_LINE_CAP_ROUND);
                    GdipSetPenEndCap(pen_ptr, GP_LINE_CAP_ROUND);
                    GdipDrawLine(
                        g,
                        pen_ptr,
                        cx + (r_body * 0.25) * rad.cos(),
                        cy + (r_body * 0.25) * rad.sin(),
                        cx + (r_body * 0.82) * rad.cos(),
                        cy + (r_body * 0.82) * rad.sin(),
                    );
                    GdipDeletePen(pen_ptr);
                }
            });

            // Label & value readout below knob
            let half_w = 42;
            let ty = ks.cy + ks.dia / 2 + 2;
            draw_text(
                dc,
                lbl,
                self.s(ks.cx - half_w),
                self.s(ty),
                self.s(ks.cx + half_w),
                self.s(ty + 12),
                self.fonts.micro,
                if enabled { p.muted } else { p.subtle },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &vtxt,
                self.s(ks.cx - half_w),
                self.s(ty + 11),
                self.s(ks.cx + half_w),
                self.s(ty + 24),
                self.fonts.mono_bold,
                if enabled { p.bright } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_wing_visualizer(
        &self,
        dc: HDC,
        plug: BuiltInPlugin,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        enabled: bool,
    ) {
        let p = self.pal();
        let stroke_col = if enabled { p.accent_hi } else { p.subtle };
        let fill_alpha: u8 = if enabled { 46 } else { 20 };

        match plug {
            BuiltInPlugin::BasiQ => {
                // Live 3-band Baxandall EQ frequency response curve around 0 dB centerline
                let mid_y = vy + vh / 2;
                let lo = self.cfg.basiq_low as f32;
                let mi = self.cfg.basiq_mid as f32;
                let hi = self.cfg.basiq_high as f32;
                let mut pts = [(0.0f32, 0.0f32); 25];
                for i in 0..25 {
                    let u = i as f32 / 24.0;
                    // Smooth Baxandall shelf/bell shape across 20 Hz..20 kHz
                    let w_lo = 1.0 / (1.0 + ((u - 0.18) * 9.0).exp());
                    let w_hi = 1.0 / (1.0 + ((0.80 - u) * 9.0).exp());
                    let w_mi = (-((u - 0.50) * 4.4).powi(2)).exp();
                    let db = (lo * w_lo + mi * w_mi + hi * w_hi).clamp(-14.0, 14.0);
                    pts[i] = (
                        self.s(vx + 8) as f32 + u * (self.s(vw - 16) as f32),
                        self.s(mid_y) as f32 - db * (self.s(22) as f32 / 14.0),
                    );
                }
                unsafe {
                    fill_rect(dc, self.s(vx + 8), self.s(mid_y), self.s(vx + vw - 8), self.s(mid_y) + 1, p.border);
                    draw_curve_with_fill(dc, &pts, self.s(mid_y) as f32, stroke_col, fill_alpha);
                    draw_text(dc, "110Hz", self.s(vx + 8), self.s(vy + vh - 14), self.s(vx + 60), self.s(vy + vh - 2), self.fonts.mono_small, p.subtle, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "1.1kHz", self.s(vx + vw / 2 - 24), self.s(vy + vh - 14), self.s(vx + vw / 2 + 24), self.s(vy + vh - 2), self.fonts.mono_small, p.subtle, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "7.5kHz", self.s(vx + vw - 56), self.s(vy + vh - 14), self.s(vx + vw - 8), self.s(vy + vh - 2), self.fonts.mono_small, p.subtle, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            BuiltInPlugin::LoVend => {
                // Resonant sub-harmonic bell curve positioned at `lovend_freq_hz`
                let base_y = vy + vh - 12;
                let freq_u = ((self.cfg.lovend_freq_hz as f32 - MIN_LOVEND_HZ as f32)
                    / (MAX_LOVEND_HZ - MIN_LOVEND_HZ) as f32)
                    .clamp(0.0, 1.0);
                let center_u = 0.14 + freq_u * 0.56;
                let amp = (self.cfg.lovend_boost as f32 / 100.0) * (self.s(36) as f32);
                let mut pts = [(0.0f32, 0.0f32); 25];
                for i in 0..25 {
                    let u = i as f32 / 24.0;
                    let bell = (-((u - center_u) * 6.5).powi(2)).exp();
                    pts[i] = (
                        self.s(vx + 8) as f32 + u * (self.s(vw - 16) as f32),
                        self.s(base_y) as f32 - bell * amp,
                    );
                }
                let txt = format!("SUB · {} Hz · +{}%", self.cfg.lovend_freq_hz, self.cfg.lovend_boost);
                unsafe {
                    fill_rect(dc, self.s(vx + 8), self.s(base_y), self.s(vx + vw - 8), self.s(base_y) + 1, p.border);
                    draw_curve_with_fill(dc, &pts, self.s(base_y) as f32, stroke_col, fill_alpha);
                    draw_text(dc, &txt, self.s(vx + 10), self.s(vy + 4), self.s(vx + vw - 10), self.s(vy + 18), self.fonts.mono_small, if enabled { p.accent_hi } else { p.muted }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            BuiltInPlugin::Wider => {
                // Symmetric L -- C -- R stereo spread bar + Mono-Safe / Haas badge
                let cx = vx + vw / 2;
                let half_max = (vw - 44) / 2;
                let half = ((half_max as f32) * (self.cfg.wider_amount as f32 / 200.0)).round() as i32;
                let badge = if self.cfg.wider_haas_ms == 0 {
                    format!("100% MONO-SAFE · {}%", self.cfg.wider_amount)
                } else {
                    format!("WIDE {}% + HAAS {}ms", self.cfg.wider_amount, self.cfg.wider_haas_ms)
                };
                let bcol = if !enabled {
                    p.subtle
                } else if self.cfg.wider_haas_ms == 0 {
                    p.good
                } else {
                    p.accent_hi
                };
                unsafe {
                    draw_text(dc, "L", self.s(vx + 10), self.s(vy + 8), self.s(vx + 24), self.s(vy + 22), self.fonts.mono_bold, p.muted, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "C", self.s(cx - 8), self.s(vy + 8), self.s(cx + 8), self.s(vy + 22), self.fonts.mono_small, p.subtle, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "R", self.s(vx + vw - 24), self.s(vy + 8), self.s(vx + vw - 10), self.s(vy + 22), self.fonts.mono_bold, p.muted, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    fill_round_rect(dc, self.s(vx + 22), self.s(vy + 26), self.s(vx + vw - 22), self.s(vy + 36), self.s(5), p.card, p.border);
                    if half > 1 {
                        fill_round_rect(dc, self.s(cx - half), self.s(vy + 27), self.s(cx + half), self.s(vy + 35), self.s(4), stroke_col, stroke_col);
                    }
                    fill_rect(dc, self.s(cx), self.s(vy + 23), self.s(cx) + 1, self.s(vy + 39), p.subtle);
                    draw_text(dc, &badge, self.s(vx + 8), self.s(vy + 43), self.s(vx + vw - 8), self.s(vy + 59), self.fonts.mono_small, bcol, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            BuiltInPlugin::Panipulator => {
                let cx = vx + vw / 2;
                let px = cx + (((vw - 48) as f32 * 0.5) * (self.cfg.panip_pan as f32 / 100.0)).round() as i32;
                let mode_txt = format!("MODE: {}", PanipulatorMode::from_u8(self.cfg.panip_mode).label().to_uppercase());
                let pol_txt = match (self.cfg.panip_flip_l, self.cfg.panip_flip_r) {
                    (true, true) => "ØL ØR",
                    (true, false) => "ØL",
                    (false, true) => "ØR",
                    (false, false) => "Ø NORM",
                };
                let pol_col = if enabled && (self.cfg.panip_flip_l || self.cfg.panip_flip_r) {
                    p.hot
                } else {
                    p.subtle
                };
                unsafe {
                    draw_text(dc, &mode_txt, self.s(vx + 10), self.s(vy + 6), self.s(vx + 170), self.s(vy + 20), self.fonts.mono_small, p.muted, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, pol_txt, self.s(vx + 170), self.s(vy + 6), self.s(vx + vw - 10), self.s(vy + 20), self.fonts.mono_bold, pol_col, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    fill_round_rect(dc, self.s(vx + 22), self.s(vy + 33), self.s(vx + vw - 22), self.s(vy + 37), self.s(2), p.border, p.border);
                    fill_rect(dc, self.s(cx), self.s(vy + 28), self.s(cx) + 1, self.s(vy + 42), p.subtle);
                    let fl = cx.min(px);
                    let fr = cx.max(px);
                    if fr - fl > 1 {
                        fill_rect(dc, self.s(fl), self.s(vy + 33), self.s(fr), self.s(vy + 37), stroke_col);
                    }
                    fill_circle(dc, self.s(px - 5), self.s(vy + 30), self.s(10), if enabled { COL_WHITE } else { p.muted });
                    draw_text(dc, "L", self.s(vx + 18), self.s(vy + 46), self.s(vx + 32), self.s(vy + 59), self.fonts.mono_small, p.subtle, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "C", self.s(cx - 8), self.s(vy + 46), self.s(cx + 8), self.s(vy + 59), self.fonts.mono_small, p.subtle, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "R", self.s(vx + vw - 32), self.s(vy + 46), self.s(vx + vw - 18), self.s(vy + 59), self.fonts.mono_small, p.subtle, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            BuiltInPlugin::PitchProof => {
                let cx = vx + vw / 2;
                let px = cx + (((vw - 44) as f32 * 0.5) * (self.cfg.pitch_semitones as f32 / 12.0)).round() as i32;
                let txt = format!("{:+} ST · {}% WET", self.cfg.pitch_semitones, self.cfg.pitch_blend);
                unsafe {
                    draw_text(dc, "INTERVAL", self.s(vx + 10), self.s(vy + 6), self.s(vx + 96), self.s(vy + 20), self.fonts.mono_small, p.subtle, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, &txt, self.s(vx + 96), self.s(vy + 6), self.s(vx + vw - 10), self.s(vy + 20), self.fonts.mono_bold, stroke_col, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    fill_rect(dc, self.s(vx + 20), self.s(vy + 35), self.s(vx + vw - 20), self.s(vy + 37), p.border);
                    for st in [-12, -6, 0, 6, 12] {
                        let tx = cx + (((vw - 44) as f32 * 0.5) * (st as f32 / 12.0)).round() as i32;
                        fill_rect(dc, self.s(tx), self.s(vy + 31), self.s(tx) + 1, self.s(vy + 41), p.subtle);
                    }
                    let fl = cx.min(px);
                    let fr = cx.max(px);
                    if fr - fl > 1 {
                        fill_rect(dc, self.s(fl), self.s(vy + 34), self.s(fr), self.s(vy + 38), stroke_col);
                    }
                    fill_circle(dc, self.s(px - 5), self.s(vy + 31), self.s(10), stroke_col);
                    draw_text(dc, "-12", self.s(vx + 14), self.s(vy + 46), self.s(vx + 44), self.s(vy + 59), self.fonts.mono_small, p.subtle, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "0", self.s(cx - 10), self.s(vy + 46), self.s(cx + 10), self.s(vy + 59), self.fonts.mono_small, p.subtle, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "+12", self.s(vx + vw - 44), self.s(vy + 46), self.s(vx + vw - 14), self.s(vy + 59), self.fonts.mono_small, p.subtle, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            BuiltInPlugin::CleanGate => {
                // Live Input Level bar + Threshold marker + OPEN/CLOSED LED + live GR dB
                let (gate_open, gr_db, in_pk) = dsp::cleangate_telemetry();
                let in_db = if in_pk > 1e-4 { (20.0 * in_pk.log10()).clamp(-70.0, 0.0) } else { -70.0 };
                let in_norm = ((in_db + 70.0) / 70.0).clamp(0.0, 1.0);
                let th_norm = ((self.cfg.cgate_thresh_db as f32 + 70.0) / 70.0).clamp(0.0, 1.0);
                let bar_l = vx + 12;
                let bar_w = vw - 24;
                let fill_w = ((bar_w as f32) * in_norm).round() as i32;
                let th_x = bar_l + ((bar_w as f32) * th_norm).round() as i32;
                let state_txt = if !enabled {
                    "BYPASSED".to_string()
                } else if gate_open {
                    "GATE OPEN · 1:1".to_string()
                } else {
                    format!("CLOSED · -{:.0} dB", gr_db)
                };
                let state_col = if !enabled {
                    p.subtle
                } else if gate_open {
                    p.good
                } else {
                    p.warn
                };
                unsafe {
                    fill_circle(dc, self.s(vx + 12), self.s(vy + 11), self.s(6), state_col);
                    draw_text(dc, &state_txt, self.s(vx + 22), self.s(vy + 6), self.s(vx + 170), self.s(vy + 21), self.fonts.mono_bold, state_col, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    let gr_txt = format!("GR -{:.1} dB", gr_db);
                    draw_text(dc, &gr_txt, self.s(vx + 170), self.s(vy + 6), self.s(vx + vw - 10), self.s(vy + 21), self.fonts.mono_small, if gr_db > 0.5 && enabled { p.warn } else { p.subtle }, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

                    fill_round_rect(dc, self.s(bar_l), self.s(vy + 29), self.s(bar_l + bar_w), self.s(vy + 39), self.s(4), p.card, p.border);
                    if fill_w > 2 {
                        let c = if !enabled { p.subtle } else if gate_open { p.good } else { p.warn };
                        fill_round_rect(dc, self.s(bar_l), self.s(vy + 30), self.s(bar_l + fill_w), self.s(vy + 38), self.s(3), c, c);
                    }
                    // Vertical threshold marker line
                    fill_rect(dc, self.s(th_x - 1), self.s(vy + 25), self.s(th_x + 1), self.s(vy + 43), COL_WHITE);
                    draw_text(dc, "-70dB", self.s(vx + 10), self.s(vy + 47), self.s(vx + 60), self.s(vy + 60), self.fonts.mono_small, p.subtle, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    let th_lbl = format!("TH {}dB", self.cfg.cgate_thresh_db);
                    draw_text(dc, &th_lbl, self.s(vx + 70), self.s(vy + 47), self.s(vx + vw - 60), self.s(vy + 60), self.fonts.mono_small, p.muted, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "0dB", self.s(vx + vw - 44), self.s(vy + 47), self.s(vx + vw - 10), self.s(vy + 60), self.fonts.mono_small, p.subtle, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
            BuiltInPlugin::Crystal => {
                // DeeCrystal silky air shelf + harmonic sheen curve (1kHz -> 20kHz) + De-Harsh ceiling
                let base_y = vy + vh - 16;
                let fc_u = ((self.cfg.crystal_freq_khz as f32 - MIN_CRYSTAL_KHZ as f32)
                    / (MAX_CRYSTAL_KHZ - MIN_CRYSTAL_KHZ) as f32)
                    .clamp(0.0, 1.0);
                let knee_u = 0.28 + fc_u * 0.42;
                let lift = (self.cfg.crystal_amount as f32 / 100.0) * (self.s(30) as f32);
                let mut pts = [(0.0f32, 0.0f32); 25];
                for i in 0..25 {
                    let u = i as f32 / 24.0;
                    let shelf = 1.0 / (1.0 + ((knee_u - u) * 9.0).exp());
                    let sib_tame = if self.cfg.crystal_deharsh > 0 {
                        let sib = (-((u - 0.62) * 8.0).powi(2)).exp();
                        1.0 - 0.22 * (self.cfg.crystal_deharsh as f32 / 100.0) * sib
                    } else {
                        1.0
                    };
                    pts[i] = (
                        self.s(vx + 8) as f32 + u * (self.s(vw - 16) as f32),
                        self.s(base_y) as f32 - shelf * lift * sib_tame,
                    );
                }
                let txt = format!("AIR {} kHz · +{}%", self.cfg.crystal_freq_khz, self.cfg.crystal_amount);
                unsafe {
                    fill_rect(dc, self.s(vx + 8), self.s(base_y), self.s(vx + vw - 8), self.s(base_y) + 1, p.border);
                    draw_curve_with_fill(dc, &pts, self.s(base_y) as f32, stroke_col, fill_alpha);
                    draw_text(dc, &txt, self.s(vx + 10), self.s(vy + 4), self.s(vx + vw - 10), self.s(vy + 18), self.fonts.mono_small, if enabled { p.accent_hi } else { p.muted }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "1kHz", self.s(vx + 8), self.s(vy + vh - 14), self.s(vx + 56), self.s(vy + vh - 2), self.fonts.mono_small, p.subtle, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    draw_text(dc, "20kHz", self.s(vx + vw - 56), self.s(vy + vh - 14), self.s(vx + vw - 8), self.s(vy + vh - 2), self.fonts.mono_small, p.subtle, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Announcements & Updater Screens
    // -----------------------------------------------------------------------

    unsafe fn paint_banner_announcement(&self, dc: HDC, ox: i32, y: i32) {
        let Some(ann) = self.visible_announcement() else {
            return;
        };
        let p = self.pal();
        let col = match ann.level {
            AnnouncementLevel::Critical => p.hot,
            AnnouncementLevel::Warn => p.warn,
            AnnouncementLevel::Promo | AnnouncementLevel::Info => p.accent_hi,
        };
        unsafe {
            fill_round_rect(
                dc,
                self.s(ox + 12),
                self.s(y),
                self.s(ox + PANEL_W - 12),
                self.s(y + 28),
                self.s(6),
                mix_color(p.card, col, 14, 100),
                mix_color(p.border, col, 55, 100),
            );
            let msg = match ann.cta.as_deref().filter(|s| !s.is_empty()) {
                Some(cta) => format!("{} · {cta}", ann.text),
                None => ann.text.clone(),
            };
            let right_lim = if ann.dismissible { PANEL_W - 34 } else { PANEL_W - 18 };
            draw_text(
                dc,
                &msg,
                self.s(ox + 18),
                self.s(y),
                self.s(ox + right_lim),
                self.s(y + 28),
                self.fonts.small,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            if ann.dismissible {
                draw_text(
                    dc,
                    "×",
                    self.s(ox + PANEL_W - 34),
                    self.s(y),
                    self.s(ox + PANEL_W - 14),
                    self.s(y + 28),
                    self.fonts.bold,
                    p.muted,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    unsafe fn paint_fullscreen_announcement(&self, dc: HDC, w: i32, h: i32) {
        let p = self.pal();
        let Some(ann) = self.visible_announcement() else {
            return;
        };
        let col = match ann.level {
            AnnouncementLevel::Critical => p.hot,
            AnnouncementLevel::Warn => p.warn,
            AnnouncementLevel::Promo | AnnouncementLevel::Info => p.accent,
        };
        let title_str = ann.title.as_deref().unwrap_or("Announcement");
        unsafe {
            fill_round_rect(dc, 0, 0, w - 1, h - 1, self.s(p.win_r), p.bg, col);
            fill_rect(dc, 1, 1, w - 1, self.s(HDR_H), p.hdr);
            draw_text(dc, "Phoenix Stereo · Notice", self.s(14), 0, self.s(PANEL_W - 40), self.s(HDR_H), self.fonts.title, p.bright, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            self.paint_hdr_btn(dc, PANEL_W - 28, "×", HitZone::BtnHide, false);
            draw_text(dc, title_str, self.s(22), self.s(78), self.s(PANEL_W - 22), self.s(120), self.fonts.title, col, DT_CENTER | DT_VCENTER | DT_WORDBREAK | DT_NOPREFIX);
            draw_text(dc, &ann.text, self.s(22), self.s(132), self.s(PANEL_W - 22), self.s(320), self.fonts.normal, p.bright, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
            if ann.url.as_deref().is_some_and(|u| !u.is_empty()) {
                let cta = ann.cta.as_deref().filter(|s| !s.is_empty()).unwrap_or("Open Link");
                fill_round_rect(dc, self.s(24), self.s(344), self.s(PANEL_W - 24), self.s(382), self.s(7), col, col);
                draw_text(dc, cta, self.s(24), self.s(344), self.s(PANEL_W - 24), self.s(382), self.fonts.bold, COL_WHITE, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
            if ann.dismissible {
                fill_round_rect(dc, self.s(24), self.s(392), self.s(PANEL_W - 24), self.s(426), self.s(7), p.card, p.border);
                draw_text(dc, "Dismiss", self.s(24), self.s(392), self.s(PANEL_W - 24), self.s(426), self.fonts.bold, p.muted, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        }
    }

    unsafe fn paint_updater_screen(&self, dc: HDC, w: i32, h: i32) {
        let p = self.pal();
        let (checking, downloading, staged, installed, failed, status_msg) =
            crate::update_status_snapshot();
        unsafe {
            fill_round_rect(dc, 0, 0, w - 1, h - 1, self.s(p.win_r), p.bg, p.border);
            fill_rect(dc, 1, 1, w - 1, self.s(HDR_H), p.hdr);
            draw_text(dc, "Phoenix Stereo · Updater", self.s(14), 0, self.s(PANEL_W - 64), self.s(HDR_H), self.fonts.title, p.bright, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            self.paint_hdr_btn(dc, PANEL_W - 54, "←", HitZone::UpdBackBtn, false);
            self.paint_hdr_btn(dc, PANEL_W - 28, "×", HitZone::BtnHide, false);

            let cur_txt = format!("Installed: v{}", env!("CARGO_PKG_VERSION"));
            draw_text(dc, &cur_txt, self.s(18), self.s(54), self.s(PANEL_W - 18), self.s(74), self.fonts.mono, p.muted, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

            fill_round_rect(dc, self.s(16), self.s(82), self.s(PANEL_W - 16), self.s(244), self.s(8), p.card, p.border);
            let (head, head_col, body) = if let Some(info) = &self.update_info {
                let c = match info.importance {
                    UpdateImportance::Critical => p.hot,
                    UpdateImportance::Recommended => p.accent_hi,
                    UpdateImportance::Hotfix => p.good,
                };
                (
                    format!("Update Available: {}", info.latest_version),
                    c,
                    if !status_msg.is_empty() {
                        status_msg
                    } else {
                        info.message.clone().unwrap_or_else(|| "A new release is ready.".into())
                    },
                )
            } else if checking {
                ("Checking GitHub...".into(), p.accent_hi, "Contacting github.com/99f9/PhoenixStereo".into())
            } else {
                ("You're up to date".into(), p.good, if !status_msg.is_empty() { status_msg } else { "Latest version installed.".into() })
            };
            draw_text(dc, &head, self.s(26), self.s(94), self.s(PANEL_W - 26), self.s(118), self.fonts.title, head_col, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            draw_text(dc, &body, self.s(26), self.s(124), self.s(PANEL_W - 26), self.s(234), self.fonts.small, if failed { p.hot } else { p.text }, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);

            let primary_lbl = if downloading {
                "Downloading..."
            } else if staged || installed {
                "Staged · Restart Discord"
            } else {
                "1-Click Update Now"
            };
            fill_round_rect(dc, self.s(16), self.s(260), self.s(PANEL_W - 16), self.s(294), self.s(7), p.accent, p.accent);
            draw_text(dc, primary_lbl, self.s(16), self.s(260), self.s(PANEL_W - 16), self.s(294), self.fonts.bold, COL_WHITE, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

            self.paint_seg_btn(dc, 16, 304, 138, 28, "Check Now", false, false, false, self.hover == HitZone::UpdCheckBtn);
            self.paint_seg_btn(dc, 162, 304, PANEL_W - 178, 28, "Release Page", false, false, false, self.hover == HitZone::UpdOpenBtn);
            self.paint_seg_btn(dc, 16, 342, PANEL_W - 32, 28, "← Back to Controls", false, false, false, self.hover == HitZone::UpdBackBtn);
        }
    }
}

// ---------------------------------------------------------------------------
// Thread Entry & Win32 Window Procedure
// ---------------------------------------------------------------------------

unsafe extern "system" fn ui_thread_proc(_param: *mut c_void) -> DWORD {
    let hmod = UI_HMODULE.load(Ordering::Acquire) as HMODULE;
    let mut gp_token: usize = 0;
    let gp_in = GdiplusStartupInput {
        gdiplus_version: 1,
        debug_event_callback: core::ptr::null(),
        suppress_background_thread: FALSE,
        suppress_external_codecs: FALSE,
    };
    let gp_ok = unsafe { GdiplusStartup(&mut gp_token, &gp_in, core::ptr::null_mut()) } == 0;

    let class_w = wide_z(CLASS_NAME);
    let wc = WNDCLASSEXW {
        cbSize: core::mem::size_of::<WNDCLASSEXW>() as UINT,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: overlay_wnd_proc,
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hmod,
        hIcon: core::ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(core::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: core::ptr::null_mut(),
        lpszMenuName: core::ptr::null(),
        lpszClassName: class_w.as_ptr(),
        hIconSm: core::ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };

    let title_w = wide_z("Phoenix Stereo");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            PILL_W,
            PILL_H,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            hmod,
            core::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        if gp_ok {
            unsafe { GdiplusShutdown(gp_token) };
        }
        UI_RUNNING.store(false, Ordering::Release);
        return 0;
    }

    UI_HWND.store(hwnd as usize, Ordering::Release);
    unsafe {
        // NOTE: Do NOT call SetLayeredWindowAttributes when using UpdateLayeredWindow (ULW_ALPHA)!
        let state = Box::new(OverlayState::new(hwnd));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        RegisterHotKey(hwnd, HOTKEY_TOGGLE_UI, MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, b'S' as UINT);
        SetTimer(hwnd, TIMER_SYNC, 180, core::ptr::null());
        SetTimer(hwnd, TIMER_ANIM, 16, core::ptr::null()); // 60 FPS smooth transitions
    }

    let mut msg = core::mem::MaybeUninit::<MSG>::zeroed();
    while unsafe { GetMessageW(msg.as_mut_ptr(), core::ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(msg.as_ptr());
            DispatchMessageW(msg.as_ptr());
        }
    }

    UI_HWND.store(0, Ordering::Release);
    unsafe { UnregisterClassW(class_w.as_ptr(), hmod) };
    if gp_ok {
        unsafe { GdiplusShutdown(gp_token) };
    }
    UI_RUNNING.store(false, Ordering::Release);
    0
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut OverlayState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => 1,
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_SETCURSOR => {
            let cur = match state.hover {
                HitZone::HeaderDrag => IDC_SIZEALL,
                HitZone::Knob(_) => IDC_SIZENS,
                HitZone::None => IDC_ARROW,
                _ => IDC_HAND,
            };
            unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), cur)) };
            1
        }
        WM_TIMER => {
            if wparam == TIMER_SYNC {
                unsafe { state.sync_with_owner() };
            } else if wparam == TIMER_ANIM {
                unsafe { state.step_animations_and_telemetry() };
            }
            0
        }
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_TOGGLE_UI {
                if state.hidden_by_user {
                    state.hidden_by_user = false;
                } else {
                    state.cfg.ui_minimized = !state.cfg.ui_minimized;
                    if state.cfg.ui_minimized {
                        state.open_plugin = None;
                        state.wing_anim = 0.0;
                        state.last_rendered_plugin = None;
                    }
                    state.commit_config();
                }
                state.last_win_rect = (0, 0, 0, 0);
                unsafe { state.sync_with_owner() };
            }
            0
        }
        WM_PAINT => {
            let mut ps = core::mem::MaybeUninit::<PAINTSTRUCT>::zeroed();
            let _ = unsafe { BeginPaint(hwnd, ps.as_mut_ptr()) };
            unsafe { EndPaint(hwnd, ps.as_ptr()) };
            0
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as DWORD,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
                state.tracking_mouse = true;
            }
            let lx = state.to_logical((lparam & 0xFFFF) as i16 as i32);
            let ly = state.to_logical(((lparam >> 16) & 0xFFFF) as i16 as i32);

            if let Some((kind, start_y, start_val, min, max)) = state.dragging_knob {
                let dy = start_y - ly;
                let fine = (wparam & MK_SHIFT) != 0;
                let scale = if fine { 360.0 } else { 130.0 };
                let span = (max - min) as f32;
                let nv = (start_val as f32 + (dy as f32 / scale) * span).round() as i32;
                state.set_knob_value(kind, nv.clamp(min, max));
                state.apply_live_only();
                return 0;
            }
            if let Some((kind, x0, x1)) = state.dragging_slider {
                state.apply_slider_at(kind, lx, x0, x1);
                return 0;
            }
            if state.dragging_window {
                let mut pt = POINT::default();
                unsafe { GetCursorPos(&mut pt) };
                let dx = pt.x - state.drag_start_cursor.x;
                let dy = pt.y - state.drag_start_cursor.y;
                if dx.abs() > 3 || dy.abs() > 3 {
                    state.drag_moved = true;
                }
                if state.drag_moved {
                    unsafe {
                        SetWindowPos(
                            hwnd,
                            core::ptr::null_mut(),
                            state.drag_start_win.x + dx,
                            state.drag_start_win.y + dy,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                return 0;
            }

            let z = state.hit_test(lx, ly);
            if z != state.hover {
                state.hover = z;
                unsafe { state.render_layered(None) };
            }
            0
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            if state.hover != HitZone::None {
                state.hover = HitZone::None;
                unsafe { state.render_layered(None) };
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as i32;
            let step_dir = if delta > 0 { 1 } else { -1 };
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe { ScreenToClient(hwnd, &mut pt) };
            let lx = state.to_logical(pt.x);
            let ly = state.to_logical(pt.y);
            if let HitZone::Knob(k) = state.hit_test(lx, ly) {
                if let Some(plug) = state.open_plugin {
                    if let Some(ks) = state.knob_specs_for_plugin(plug).into_iter().find(|s| s.kind == k) {
                        let span = ks.max - ks.min;
                        let step = if span > 120 { 5 } else if span > 60 { 2 } else { 1 };
                        let cur = state.knob_value(k);
                        state.set_knob_value(k, (cur + step_dir * step).clamp(ks.min, ks.max));
                        state.commit_config();
                    }
                }
            } else if let HitZone::Slider(SliderKind::Gain) = state.hit_test(lx, ly) {
                state.cfg.gain_db = (state.cfg.gain_db + step_dir as i16).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                state.commit_config();
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let lx = state.to_logical((lparam & 0xFFFF) as i16 as i32);
            let ly = state.to_logical(((lparam >> 16) & 0xFFFF) as i16 as i32);
            match state.hit_test(lx, ly) {
                HitZone::Knob(k) => {
                    if let Some(plug) = state.open_plugin {
                        if let Some(ks) = state.knob_specs_for_plugin(plug).into_iter().find(|s| s.kind == k) {
                            state.set_knob_value(k, ks.default);
                            state.commit_config();
                        }
                    }
                }
                HitZone::Slider(SliderKind::Gain) => {
                    state.cfg.gain_db = 0;
                    state.commit_config();
                }
                _ => {}
            }
            0
        }
        WM_LBUTTONDOWN => {
            let lx = state.to_logical((lparam & 0xFFFF) as i16 as i32);
            let ly = state.to_logical(((lparam >> 16) & 0xFFFF) as i16 as i32);
            let zone = state.hit_test(lx, ly);
            match zone {
                HitZone::HeaderDrag | HitZone::PillBody => {
                    let mut pt = POINT::default();
                    let mut wr = RECT::default();
                    unsafe {
                        GetCursorPos(&mut pt);
                        GetWindowRect(hwnd, &mut wr);
                        SetCapture(hwnd);
                    }
                    state.dragging_window = true;
                    state.drag_moved = false;
                    state.drag_start_cursor = pt;
                    state.drag_start_win = POINT { x: wr.left, y: wr.top };
                }
                HitZone::Slider(sk) => {
                    let (x0, x1) = state.slider_track_x(sk);
                    state.dragging_slider = Some((sk, x0, x1));
                    unsafe { SetCapture(hwnd) };
                    state.apply_slider_at(sk, lx, x0, x1);
                }
                HitZone::Knob(k) => {
                    if let Some(plug) = state.open_plugin {
                        if let Some(ks) = state.knob_specs_for_plugin(plug).into_iter().find(|s| s.kind == k) {
                            let cur = state.knob_value(k);
                            state.dragging_knob = Some((k, ly, cur, ks.min, ks.max));
                            unsafe { SetCapture(hwnd) };
                        }
                    }
                }
                _ => unsafe { state.handle_click(zone) },
            }
            0
        }
        WM_CAPTURECHANGED => {
            if state.dragging_slider.is_some() || state.dragging_knob.is_some() || state.dragging_window {
                let dirty = state.value_dirty;
                state.dragging_slider = None;
                state.dragging_knob = None;
                state.dragging_window = false;
                state.drag_moved = false;
                if dirty {
                    state.commit_config();
                }
                unsafe { state.render_layered(None) };
            }
            0
        }
        WM_LBUTTONUP => {
            if state.dragging_slider.is_some() || state.dragging_knob.is_some() {
                state.dragging_slider = None;
                state.dragging_knob = None;
                unsafe { ReleaseCapture() };
                if state.value_dirty {
                    state.commit_config();
                }
                return 0;
            }
            if state.dragging_window {
                let was_pill = state.is_minimized();
                let moved = state.drag_moved;
                state.dragging_window = false;
                state.drag_moved = false;
                unsafe { ReleaseCapture() };
                if moved {
                    if !state.owner.is_null() {
                        let mut cr = RECT::default();
                        if unsafe { GetClientRect(state.owner, &mut cr) } != FALSE {
                            let mut tl = POINT { x: 0, y: 0 };
                            unsafe { ClientToScreen(state.owner, &mut tl) };
                            let mut wr = RECT::default();
                            if unsafe { GetWindowRect(hwnd, &mut wr) } != FALSE {
                                let main_left = wr.left + state.s(state.main_origin_x());
                                state.cfg.ui_offset_x = state.to_logical(main_left - tl.x);
                                if was_pill {
                                    let bl_y = tl.y + (cr.bottom - cr.top);
                                    state.cfg.ui_offset_y = state.to_logical(bl_y - wr.bottom);
                                } else {
                                    let top_y = state.to_logical(wr.top - tl.y);
                                    state.top_anchor_y = Some(top_y);
                                    let owner_h_log = state.to_logical(cr.bottom - cr.top);
                                    state.cfg.ui_offset_y = (owner_h_log - top_y - 520).max(12);
                                }
                                state.last_win_rect = (0, 0, 0, 0);
                            }
                        }
                    }
                    state.commit_config();
                    unsafe { state.sync_with_owner() };
                } else if was_pill {
                    unsafe { state.handle_click(HitZone::PillBody) };
                }
            }
            0
        }
        WM_RBUTTONUP => {
            if state.is_minimized() {
                unsafe { state.handle_click(HitZone::BtnHide) };
            } else {
                let lx = state.to_logical((lparam & 0xFFFF) as i16 as i32);
                let ly = state.to_logical(((lparam >> 16) & 0xFFFF) as i16 as i32);
                match state.hit_test(lx, ly) {
                    HitZone::HeaderThemeCycle => {
                        let prev = state.cfg.ui_theme.prev();
                        unsafe { state.apply_theme(prev) };
                    }
                    HitZone::PluginChip(plug) => {
                        let next = !plug.is_enabled(&state.cfg);
                        plug.set_enabled(&mut state.cfg, next);
                        state.commit_config();
                        state.show_toast(format!("{}: {}", plug.label(), if next { "ON" } else { "OFF" }));
                    }
                    _ => {}
                }
            }
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            unsafe {
                KillTimer(hwnd, TIMER_SYNC);
                KillTimer(hwnd, TIMER_ANIM);
                UnregisterHotKey(hwnd, HOTKEY_TOGGLE_UI);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let mut boxed = Box::from_raw(ptr);
                boxed.backbuf.destroy();
                boxed.fonts.destroy();
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ---------------------------------------------------------------------------
// Owner Discovery & Anti-Aliased GDI+ Helpers
// ---------------------------------------------------------------------------

struct EnumCtx {
    pid: DWORD,
    self_hwnd: HWND,
    best_hwnd: HWND,
    best_area: i64,
}

unsafe extern "system" fn enum_phoenix_wnd_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam as *mut EnumCtx) };
    if hwnd == ctx.self_hwnd {
        return TRUE;
    }
    let mut pid: DWORD = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != ctx.pid || unsafe { IsWindowVisible(hwnd) } == FALSE {
        return TRUE;
    }
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as DWORD;
    if (ex & WS_EX_TOOLWINDOW) != 0 {
        return TRUE;
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut r) } == FALSE {
        return TRUE;
    }
    let w = (r.right - r.left) as i64;
    let h = (r.bottom - r.top) as i64;
    if w >= 360 && h >= 240 && w * h > ctx.best_area {
        ctx.best_area = w * h;
        ctx.best_hwnd = hwnd;
    }
    TRUE
}

unsafe fn find_main_phoenix_window(self_hwnd: HWND) -> HWND {
    let mut ctx = EnumCtx {
        pid: unsafe { GetCurrentProcessId() },
        self_hwnd,
        best_hwnd: core::ptr::null_mut(),
        best_area: 0,
    };
    unsafe { EnumWindows(enum_phoenix_wnd_proc, (&mut ctx as *mut EnumCtx) as LPARAM) };
    ctx.best_hwnd
}

unsafe fn get_window_dpi(hwnd: HWND) -> i32 {
    type FnGetDpiForWindow = unsafe extern "system" fn(HWND) -> UINT;
    if !hwnd.is_null() {
        let user32_w = wide_z("user32.dll");
        let h = unsafe { GetModuleHandleW(user32_w.as_ptr()) };
        if !h.is_null() {
            let p = unsafe { GetProcAddress(h, b"GetDpiForWindow\0".as_ptr()) };
            if !p.is_null() {
                let f: FnGetDpiForWindow = unsafe { core::mem::transmute(p) };
                let dpi = unsafe { f(hwnd) } as i32;
                if (72..=384).contains(&dpi) {
                    return dpi;
                }
            }
        }
    }
    let dc = unsafe { GetDC(core::ptr::null_mut()) };
    if dc.is_null() {
        return 96;
    }
    let dpi = unsafe { GetDeviceCaps(dc, LOGPIXELSX) };
    unsafe { ReleaseDC(core::ptr::null_mut(), dc) };
    if (72..=384).contains(&dpi) { dpi } else { 96 }
}

#[inline]
fn in_rect(x: i32, y: i32, l: i32, t: i32, r: i32, b: i32) -> bool {
    x >= l && x <= r && y >= t && y <= b
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn open_url_in_browser(url: &str) {
    let verb = wide_z("open");
    let target = wide_z(url);
    unsafe {
        ShellExecuteW(
            core::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn open_sound_recording_settings() {
    let verb = wide_z("open");
    let file = wide_z("rundll32.exe");
    let params = wide_z("shell32.dll,Control_RunDLL mmsys.cpl,,1");
    unsafe {
        ShellExecuteW(
            core::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            core::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

unsafe fn fill_rect(dc: HDC, l: i32, t: i32, r: i32, b: i32, color: COLORREF) {
    let rc = RECT { left: l, top: t, right: r, bottom: b };
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        let old_brush = SelectObject(dc, brush);
        SetDCBrushColor(dc, color);
        FillRect(dc, &rc, brush);
        SelectObject(dc, old_brush);
    }
}

#[inline]
const fn colorref_to_argb(c: COLORREF, alpha: u8) -> u32 {
    let r = c & 0xFF;
    let g = (c >> 8) & 0xFF;
    let b = (c >> 16) & 0xFF;
    ((alpha as u32) << 24) | (r << 16) | (g << 8) | b
}

thread_local! {
    static GP_FRAME_CACHE: core::cell::Cell<(HDC, GpGraphics)> =
        const { core::cell::Cell::new((core::ptr::null_mut(), core::ptr::null_mut())) };
}

unsafe fn gp_cache_flush() {
    GP_FRAME_CACHE.with(|cell| {
        let (_, g) = cell.replace((core::ptr::null_mut(), core::ptr::null_mut()));
        if !g.is_null() {
            unsafe { GdipDeleteGraphics(g) };
        }
    });
}

unsafe fn with_gp_graphics<F: FnOnce(GpGraphics)>(dc: HDC, f: F) {
    let g = GP_FRAME_CACHE.with(|cell| {
        let (cached_dc, cached_g) = cell.get();
        if cached_dc == dc && !cached_g.is_null() {
            return cached_g;
        }
        if !cached_g.is_null() {
            unsafe { GdipDeleteGraphics(cached_g) };
            cell.set((core::ptr::null_mut(), core::ptr::null_mut()));
        }
        let mut fresh: GpGraphics = core::ptr::null_mut();
        if unsafe { GdipCreateFromHDC(dc, &mut fresh) } == 0 && !fresh.is_null() {
            unsafe {
                GdipSetSmoothingMode(fresh, GP_SMOOTHING_ANTIALIAS);
                GdipSetPixelOffsetMode(fresh, GP_PIXEL_OFFSET_HALF);
            }
            cell.set((dc, fresh));
            fresh
        } else {
            core::ptr::null_mut()
        }
    });
    if !g.is_null() {
        f(g);
    }
}

unsafe fn draw_curve_with_fill(
    dc: HDC,
    pts: &[(f32, f32)],
    baseline_y: f32,
    stroke_col: COLORREF,
    fill_alpha: u8,
) {
    if pts.len() < 2 {
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut path: GpPath = core::ptr::null_mut();
            if GdipCreatePath(GP_FILL_MODE_ALTERNATE, &mut path) == 0 && !path.is_null() {
                for w in pts.windows(2) {
                    let _ = GdipAddPathLine(path, w[0].0, w[0].1, w[1].0, w[1].1);
                }
                let last = pts[pts.len() - 1];
                let first = pts[0];
                let _ = GdipAddPathLine(path, last.0, last.1, last.0, baseline_y);
                let _ = GdipAddPathLine(path, last.0, baseline_y, first.0, baseline_y);
                let _ = GdipClosePathFigure(path);

                let mut brush: GpBrush = core::ptr::null_mut();
                if GdipCreateSolidFill(colorref_to_argb(stroke_col, fill_alpha), &mut brush) == 0 && !brush.is_null() {
                    let _ = GdipFillPath(g, brush, path);
                    let _ = GdipDeleteBrush(brush);
                }
                let _ = GdipDeletePath(path);
            }
            let mut pen: GpPen = core::ptr::null_mut();
            if GdipCreatePen1(colorref_to_argb(stroke_col, 255), 2.0, GP_UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                GdipSetPenStartCap(pen, GP_LINE_CAP_ROUND);
                GdipSetPenEndCap(pen, GP_LINE_CAP_ROUND);
                for w in pts.windows(2) {
                    let _ = GdipDrawLine(g, pen, w[0].0, w[0].1, w[1].0, w[1].1);
                }
                let _ = GdipDeletePen(pen);
            }
        });
    }
}

unsafe fn fill_bottom_round_rect(
    dc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    radius: i32,
    fill: COLORREF,
) {
    let w = (r - l) as f32;
    let h = (b - t) as f32;
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let rad = (radius as f32).clamp(0.0, (w * 0.5).min(h));
    let d = rad * 2.0;
    let x = l as f32;
    let y = t as f32;
    if d < 1.5 {
        unsafe { fill_rect(dc, l, t, r, b, fill) };
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut path: GpPath = core::ptr::null_mut();
            if GdipCreatePath(GP_FILL_MODE_ALTERNATE, &mut path) != 0 || path.is_null() {
                return;
            }
            let _ = GdipAddPathLine(path, x, y, x + w, y);
            let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
            let _ = GdipClosePathFigure(path);

            let mut brush: GpBrush = core::ptr::null_mut();
            if GdipCreateSolidFill(colorref_to_argb(fill, 255), &mut brush) == 0 && !brush.is_null() {
                let _ = GdipFillPath(g, brush, path);
                let _ = GdipDeleteBrush(brush);
            }
            let _ = GdipDeletePath(path);
        });
    }
}

unsafe fn stroke_round_rect(
    dc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    radius: i32,
    border: COLORREF,
) {
    let w = (r - l) as f32;
    let h = (b - t) as f32;
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let rad = (radius as f32).clamp(0.0, (w * 0.5).min(h * 0.5));
    let d = rad * 2.0;
    let x = l as f32;
    let y = t as f32;
    if d < 1.5 {
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut path: GpPath = core::ptr::null_mut();
            if GdipCreatePath(GP_FILL_MODE_ALTERNATE, &mut path) != 0 || path.is_null() {
                return;
            }
            let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
            let _ = GdipClosePathFigure(path);
            let mut pen: GpPen = core::ptr::null_mut();
            if GdipCreatePen1(colorref_to_argb(border, 255), 1.0, GP_UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                let _ = GdipDrawPath(g, pen, path);
                let _ = GdipDeletePen(pen);
            }
            let _ = GdipDeletePath(path);
        });
    }
}

unsafe fn fill_round_rect(
    dc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    let w = (r - l) as f32;
    let h = (b - t) as f32;
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let rad = (radius as f32).clamp(0.0, (w * 0.5).min(h * 0.5));
    let d = rad * 2.0;
    let x = l as f32;
    let y = t as f32;

    if d < 1.5 {
        unsafe { fill_rect(dc, l, t, r, b, fill) };
        return;
    }

    unsafe {
        with_gp_graphics(dc, |g| {
            let mut path: GpPath = core::ptr::null_mut();
            if GdipCreatePath(GP_FILL_MODE_ALTERNATE, &mut path) != 0 || path.is_null() {
                return;
            }
            let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
            let _ = GdipClosePathFigure(path);

            let mut brush: GpBrush = core::ptr::null_mut();
            if GdipCreateSolidFill(colorref_to_argb(fill, 255), &mut brush) == 0 && !brush.is_null() {
                let _ = GdipFillPath(g, brush, path);
                let _ = GdipDeleteBrush(brush);
            }
            if border != fill {
                let mut pen: GpPen = core::ptr::null_mut();
                if GdipCreatePen1(colorref_to_argb(border, 255), 1.0, GP_UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                    let _ = GdipDrawPath(g, pen, path);
                    let _ = GdipDeletePen(pen);
                }
            }
            let _ = GdipDeletePath(path);
        });
    }
}

unsafe fn fill_circle(dc: HDC, x: i32, y: i32, d: i32, color: COLORREF) {
    if d <= 0 {
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut brush: GpBrush = core::ptr::null_mut();
            if GdipCreateSolidFill(colorref_to_argb(color, 255), &mut brush) == 0 && !brush.is_null() {
                let _ = GdipFillEllipse(g, brush, x as f32, y as f32, d as f32, d as f32);
                let _ = GdipDeleteBrush(brush);
            }
        });
    }
}

unsafe fn draw_text(
    dc: HDC,
    text: &str,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    font: HFONT,
    color: COLORREF,
    flags: UINT,
) {
    let wtext: Vec<u16> = text.encode_utf16().collect();
    let old_font = unsafe { SelectObject(dc, font) };
    unsafe { SetTextColor(dc, color) };
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    unsafe {
        DrawTextW(dc, wtext.as_ptr(), wtext.len() as i32, &mut rc, flags);
        SelectObject(dc, old_font);
    }
}
